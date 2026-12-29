//! Workload identity policy around the runtime's default OCI start.

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::Context as _;
use futures_util::stream::{FuturesUnordered, StreamExt as _};
use wash_runtime::host::http::Router as _;
use wash_runtime::host::{Host, HostApi as _};
use wash_runtime::types::{WorkloadState, WorkloadStatus, WorkloadStopResponse};
use wash_runtime::washlet::{HostCommandHandler, HostControlDefaults, types::v2};

pub(super) struct Commands {
    pub drain: Arc<WorkloadDrain>,
    pub router: super::ExpectedHostRouter,
    pub operations: Arc<wamn_engine::operation::WamnOperation>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Owner {
    CheckingStart,
    CancelCheck,
    Starting,
    CancelStart,
    Resident,
    AwaitingDrainReport,
    OperatorStop,
    LocalStop,
    RetryStop,
}

#[derive(Debug, Default)]
struct WorkloadAdmission {
    draining: bool,
    workloads: BTreeMap<Arc<str>, Owner>,
}

/// Owns each workload from admission through teardown.
#[derive(Default)]
pub(super) struct WorkloadDrain {
    state: tokio::sync::watch::Sender<WorkloadAdmission>,
    admission_commits: tokio::sync::RwLock<()>,
}

#[derive(Debug)]
struct StartRefusal {
    id: Arc<str>,
    reason: StartRefusalType,
}

#[derive(Debug)]
enum StartRefusalType {
    Draining,
    AlreadyExists,
    Stopping,
}

impl std::fmt::Display for StartRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let reason = match self.reason {
            StartRefusalType::Draining => "host is draining",
            StartRefusalType::AlreadyExists => "workload already exists",
            StartRefusalType::Stopping => "workload is stopping",
        };
        write!(f, "start workload {}: {reason}", self.id)
    }
}

impl std::error::Error for StartRefusal {}

struct WorkloadCommand<'a> {
    drain: &'a WorkloadDrain,
    id: Arc<str>,
    active: bool,
}

impl Drop for WorkloadCommand<'_> {
    fn drop(&mut self) {
        if self.active {
            self.drain.state.send_modify(|state| {
                let owner = state
                    .workloads
                    .get_mut(&self.id)
                    .expect("active command owns workload");
                *owner = match *owner {
                    Owner::Starting => Owner::Resident,
                    _ => Owner::RetryStop,
                };
            });
        }
    }
}

impl WorkloadCommand<'_> {
    async fn start<Stop, Status>(
        mut self,
        start: impl Future<Output = anyhow::Result<v2::WorkloadStartResponse>>,
        stop: impl FnOnce(&str) -> Stop,
        status: impl Fn(&str) -> Status,
    ) -> anyhow::Result<v2::WorkloadStartResponse>
    where
        Stop: Future<Output = anyhow::Result<v2::WorkloadStopResponse>>,
        Status: Future<Output = anyhow::Result<v2::WorkloadStatusResponse>>,
    {
        if matches!(
            self.drain.state.borrow().workloads.get(&self.id),
            Some(Owner::CheckingStart | Owner::CancelCheck)
        ) {
            let removed = removed(status(&self.id).await);
            if let Err(refusal) = self.reconcile_start(removed) {
                if self.active {
                    self.stop(stop, status).await?;
                }
                return Err(refusal.into());
            }
        }
        let mut state = self.drain.state.subscribe();
        let result = tokio::select! {
            biased;
            _ = state.wait_for(|state| {
                state.draining || state.workloads.get(&self.id) == Some(&Owner::CancelStart)
            }) => None,
            result = start => Some(result),
        };
        // Dropping the start can leave native recovery in progress.
        let keep = match &result {
            Some(Ok(response))
                if response.workload_status.as_ref().is_some_and(|status| {
                    status.workload_state() == v2::WorkloadState::Running
                }) =>
            {
                true
            }
            Some(_) => !removed(status(&self.id).await),
            None => true,
        };
        let mut stop_requested = false;
        self.drain.state.send_modify(|state| {
            let owner = state
                .workloads
                .get_mut(&self.id)
                .expect("start owns workload");
            stop_requested = *owner == Owner::CancelStart;
            if stop_requested {
                *owner = Owner::OperatorStop;
            } else {
                if keep {
                    *owner = Owner::Resident;
                } else {
                    state.workloads.remove(&self.id);
                }
                self.active = false;
            }
        });

        if stop_requested {
            self.stop(stop, status).await?;
            return Err(StartRefusal {
                id: Arc::clone(&self.id),
                reason: StartRefusalType::Stopping,
            }
            .into());
        }
        result.unwrap_or_else(|| {
            Err(StartRefusal {
                id: Arc::clone(&self.id),
                reason: StartRefusalType::Draining,
            }
            .into())
        })
    }

    fn reconcile_start(&mut self, removed: bool) -> Result<(), StartRefusal> {
        let mut refusal = None;
        self.drain.state.send_modify(|state| {
            let owner = state
                .workloads
                .get_mut(&self.id)
                .expect("start owns workload");
            refusal = if *owner == Owner::CancelCheck {
                Some(StartRefusalType::Stopping)
            } else if state.draining {
                Some(StartRefusalType::Draining)
            } else if !removed {
                Some(StartRefusalType::AlreadyExists)
            } else {
                None
            };
            if refusal.is_none() {
                *owner = Owner::Starting;
            } else if matches!(refusal, Some(StartRefusalType::Stopping)) && !removed {
                *owner = Owner::OperatorStop;
            } else {
                if removed {
                    state.workloads.remove(&self.id);
                } else {
                    *owner = Owner::RetryStop;
                }
                self.active = false;
            }
        });
        refusal.map_or(Ok(()), |reason| {
            Err(StartRefusal {
                id: Arc::clone(&self.id),
                reason,
            })
        })
    }

    async fn stop<Stop, Status>(
        &mut self,
        stop: impl FnOnce(&str) -> Stop,
        status: impl FnOnce(&str) -> Status,
    ) -> anyhow::Result<v2::WorkloadStopResponse>
    where
        Stop: Future<Output = anyhow::Result<v2::WorkloadStopResponse>>,
        Status: Future<Output = anyhow::Result<v2::WorkloadStatusResponse>>,
    {
        let result = stop(&self.id).await;
        let removed = removed(status(&self.id).await);
        self.drain.state.send_modify(|state| {
            if removed {
                state.workloads.remove(&self.id);
            } else {
                *state
                    .workloads
                    .get_mut(&self.id)
                    .expect("stop owns workload") = Owner::RetryStop;
            }
        });
        self.active = false;
        result
    }
}

fn removed(status: anyhow::Result<v2::WorkloadStatusResponse>) -> bool {
    status.is_ok_and(|response| {
        response
            .workload_status
            .is_some_and(|status| status.workload_state() == v2::WorkloadState::NotFound)
    })
}

impl WorkloadDrain {
    fn start(&self, id: Arc<str>) -> Result<WorkloadCommand<'_>, StartRefusal> {
        let mut refusal = None;
        self.state.send_if_modified(|state| {
            refusal = if state.draining {
                Some(StartRefusalType::Draining)
            } else {
                match state.workloads.get_mut(&id) {
                    Some(owner @ Owner::RetryStop) => {
                        *owner = Owner::CheckingStart;
                        return true;
                    }
                    Some(_) => Some(StartRefusalType::AlreadyExists),
                    None => {
                        state.workloads.insert(Arc::clone(&id), Owner::Starting);
                        return true;
                    }
                }
            };
            false
        });
        if let Some(reason) = refusal {
            return Err(StartRefusal { id, reason });
        }
        Ok(WorkloadCommand {
            drain: self,
            id,
            active: true,
        })
    }

    #[cfg(test)]
    pub(super) fn start_for_test(&self, id: &str) {
        drop(self.start(Arc::from(id)).expect("admit test workload"));
    }

    fn stop_action(&self, id: &str) -> Result<WorkloadCommand<'_>, v2::WorkloadStopResponse> {
        let mut command = None;
        let mut found = false;
        self.state.send_if_modified(|state| {
            if let Some((key, owner)) = state.workloads.get_key_value(id) {
                found = true;
                let next = match *owner {
                    Owner::Starting => Owner::CancelStart,
                    Owner::AwaitingDrainReport => Owner::Resident,
                    Owner::CheckingStart => Owner::CancelCheck,
                    Owner::RetryStop | Owner::Resident
                        if !state.draining || *owner == Owner::RetryStop =>
                    {
                        command = Some(WorkloadCommand {
                            drain: self,
                            id: Arc::clone(key),
                            active: true,
                        });
                        Owner::OperatorStop
                    }
                    _ => return false,
                };
                *state.workloads.get_mut(id).expect("stop found workload") = next;
                return true;
            }
            false
        });
        command.ok_or_else(|| {
            let (workload_state, message) = if found {
                (WorkloadState::Stopping, "Workload is stopping")
            } else {
                (WorkloadState::NotFound, "Workload not found")
            };
            WorkloadStopResponse {
                workload_status: WorkloadStatus {
                    workload_id: id.to_owned(),
                    message: message.to_owned(),
                    workload_state,
                },
            }
            .into()
        })
    }

    pub(super) fn is_draining(&self) -> bool {
        self.state.borrow().draining
    }

    pub(super) async fn draining(&self) {
        let _ = self
            .state
            .subscribe()
            .wait_for(|state| state.draining)
            .await;
    }

    pub(super) fn begin_drain(&self) {
        self.state.send_modify(|state| {
            state.draining = true;
            for owner in state.workloads.values_mut() {
                if *owner == Owner::Resident {
                    *owner = Owner::AwaitingDrainReport;
                }
            }
        });
    }

    // The operator builds Service endpoints from workload status, not /readyz.
    fn report_status(&self, response: &mut v2::WorkloadStatusResponse) {
        let Some(status) = response.workload_status.as_mut() else {
            return;
        };
        if !self.is_draining() {
            return;
        }
        if matches!(
            status.workload_state(),
            v2::WorkloadState::Running | v2::WorkloadState::Completed
        ) {
            status.workload_state = v2::WorkloadState::Stopping.into();
            status.message.clear();
        }
        self.state.send_if_modified(|state| {
            let Some(owner @ Owner::AwaitingDrainReport) =
                state.workloads.get_mut(status.workload_id.as_str())
            else {
                return false;
            };
            *owner = Owner::Resident;
            true
        });
    }

    pub(super) async fn wait_for_drain_reports(&self) {
        self.state
            .subscribe()
            .wait_for(|state| {
                !state
                    .workloads
                    .values()
                    .any(|owner| *owner == Owner::AwaitingDrainReport)
            })
            .await
            .expect("drain owns the sender");
    }

    pub(super) fn admit_commit(&self) -> Option<tokio::sync::RwLockReadGuard<'_, ()>> {
        let commit = self.admission_commits.try_read().ok()?;
        // This decision and begin_drain read and update the same state. A
        // successful admission retains its guard until its commit finishes.
        (!self.is_draining()).then_some(commit)
    }

    pub(super) async fn wait_for_admitted_commits(&self) {
        drop(self.admission_commits.write().await);
    }

    pub(super) async fn stop_workloads(&self, host: &Host) -> anyhow::Result<()> {
        self.stop_residents(
            |id| {
                let request = wash_runtime::types::WorkloadStopRequest {
                    workload_id: id.to_owned(),
                };
                async move { host.workload_stop(request).await.map(Into::into) }
            },
            |id| {
                let request = wash_runtime::types::WorkloadStatusRequest {
                    workload_id: id.to_owned(),
                };
                async move { host.workload_status(request).await.map(Into::into) }
            },
        )
        .await
    }

    async fn stop_residents<Stop, Status>(
        &self,
        stop: impl Fn(&str) -> Stop,
        status: impl Fn(&str) -> Status,
    ) -> anyhow::Result<()>
    where
        Stop: Future<Output = anyhow::Result<v2::WorkloadStopResponse>>,
        Status: Future<Output = anyhow::Result<v2::WorkloadStatusResponse>>,
    {
        let mut state = self.state.subscribe();
        state
            .wait_for(|state| {
                !state
                    .workloads
                    .values()
                    .any(|owner| matches!(owner, Owner::Starting | Owner::CancelStart))
            })
            .await?;
        let mut residents = Vec::new();
        self.state.send_modify(|state| {
            for (id, owner) in &mut state.workloads {
                if matches!(*owner, Owner::Resident | Owner::AwaitingDrainReport) {
                    *owner = Owner::LocalStop;
                    residents.push(WorkloadCommand {
                        drain: self,
                        id: Arc::clone(id),
                        active: true,
                    });
                }
            }
        });
        let (stop, status) = (&stop, &status);
        let mut stops: FuturesUnordered<_> = residents
            .into_iter()
            .map(|mut owner| async move { owner.stop(stop, status).await.map(|_| ()) })
            .collect();
        let mut result = Ok(());
        while let Some(stopped) = stops.next().await {
            result = result.and(stopped);
        }
        state
            .wait_for(|state| {
                !state
                    .workloads
                    .values()
                    .any(|owner| *owner == Owner::OperatorStop)
            })
            .await?;
        result
    }
}

#[async_trait::async_trait]
impl HostCommandHandler for Commands {
    async fn start(
        &self,
        defaults: &HostControlDefaults,
        mut request: v2::WorkloadStartRequest,
    ) -> anyhow::Result<v2::WorkloadStartResponse> {
        let workload = request.workload.as_mut().context("start has no workload")?;
        let world = workload.wit_world.get_or_insert_default();
        for component in &world.components {
            wamn_oci_reference::validate_component_start_reference(&component.image)?;
        }
        // A start request can omit the chart's logger entry even when a guest prints.
        for interface in wamn_plugin::log::interfaces().map(v2::WitInterface::from) {
            if !world.host_interfaces.contains(&interface) {
                world.host_interfaces.push(interface);
            }
        }
        let owner = self.drain.start(Arc::from(request.workload_id.as_str()))?;
        owner
            .start(
                Box::pin(defaults.start(request)),
                |id| {
                    defaults.stop(v2::WorkloadStopRequest {
                        workload_id: id.to_owned(),
                    })
                },
                |id| {
                    defaults.status(v2::WorkloadStatusRequest {
                        workload_id: id.to_owned(),
                    })
                },
            )
            .await
    }

    async fn status(
        &self,
        defaults: &HostControlDefaults,
        request: v2::WorkloadStatusRequest,
    ) -> anyhow::Result<v2::WorkloadStatusResponse> {
        let mut response = defaults.status(request).await?;
        self.drain.report_status(&mut response);
        Ok(response)
    }

    async fn stop(
        &self,
        defaults: &HostControlDefaults,
        request: v2::WorkloadStopRequest,
    ) -> anyhow::Result<v2::WorkloadStopResponse> {
        let mut owner = match self.drain.stop_action(&request.workload_id) {
            Ok(owner) => owner,
            Err(reply) => return Ok(reply),
        };
        // Remove the old route before waiting so new requests use the replacement.
        self.router.on_workload_unbind(&request.workload_id).await?;
        let workload = Arc::clone(&owner.id);
        let stop = self
            .operations
            .stop_after_requests(&workload, defaults.stop(request));
        owner
            .stop(
                move |_| stop,
                |id| {
                    defaults.status(v2::WorkloadStatusRequest {
                        workload_id: id.to_owned(),
                    })
                },
            )
            .await
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::time::Duration;

    use tokio::time::Instant;
    use wash_runtime::host::probes::ProbeState;

    use super::super::tests::test_pools;
    use super::super::{Shutdown, shutdown_budget, stop_combined_after, stop_native_after_control};
    use super::*;

    fn stop_reply(state: v2::WorkloadState) -> v2::WorkloadStopResponse {
        v2::WorkloadStopResponse {
            workload_status: Some(v2::WorkloadStatus {
                workload_id: "app".to_owned(),
                workload_state: state.into(),
                ..Default::default()
            }),
        }
    }

    fn status_reply(state: v2::WorkloadState) -> v2::WorkloadStatusResponse {
        v2::WorkloadStatusResponse {
            workload_status: stop_reply(state).workload_status,
        }
    }

    #[tokio::test]
    async fn operator_stop_cancels_a_pending_start_and_its_owner_stops_once() {
        let drain = WorkloadDrain::default();
        let calls = Cell::new(0);
        let starting = drain.start(Arc::from("app")).unwrap();
        let mut start = std::pin::pin!(starting.start(
            std::future::pending(),
            |_| async {
                calls.set(calls.get() + 1);
                assert_eq!(
                    drain
                        .stop_action("app")
                        .err()
                        .unwrap()
                        .workload_status
                        .unwrap()
                        .workload_state(),
                    v2::WorkloadState::Stopping
                );
                Ok(stop_reply(v2::WorkloadState::Stopping))
            },
            |_| async { Ok(status_reply(v2::WorkloadState::NotFound)) },
        ));
        assert!(futures_util::poll!(&mut start).is_pending());
        let reply = drain.stop_action("app").err().unwrap();
        assert_eq!(
            reply.workload_status.unwrap().workload_state(),
            v2::WorkloadState::Stopping
        );
        assert_eq!(calls.get(), 0);
        assert!(matches!(
            start
                .await
                .unwrap_err()
                .downcast_ref::<StartRefusal>()
                .unwrap()
                .reason,
            StartRefusalType::Stopping
        ));
        assert_eq!(calls.get(), 1);
        let reply = drain.stop_action("app").err().unwrap();
        assert_eq!(
            reply.workload_status.unwrap().workload_state(),
            v2::WorkloadState::NotFound
        );
    }

    #[tokio::test]
    async fn an_incomplete_native_stop_retains_ownership_for_an_operator_retry() {
        let drain = WorkloadDrain::default();
        drain.start_for_test("app");
        let mut operator = drain.stop_action("app").unwrap();
        let (finish, finished) = tokio::sync::oneshot::channel();
        let mut stop = std::pin::pin!(operator.stop(
            |_| async {
                finished.await?;
                Ok(stop_reply(v2::WorkloadState::Stopping))
            },
            |_| async { Ok(status_reply(v2::WorkloadState::Stopping)) },
        ));
        assert!(futures_util::poll!(&mut stop).is_pending());
        drain.begin_drain();
        let mut local = std::pin::pin!(drain.stop_residents(
            |_| async { panic!("operator owns the native stop") },
            |_| async { panic!("operator owns the native status check") },
        ));
        assert!(futures_util::poll!(&mut local).is_pending());
        let reply = drain.stop_action("app").err().unwrap();
        assert_eq!(
            reply.workload_status.unwrap().workload_state(),
            v2::WorkloadState::Stopping
        );

        finish.send(()).unwrap();
        stop.await.unwrap();
        let mut retry = drain
            .stop_action("app")
            .expect("operator can retry native cleanup");
        retry
            .stop(
                |_| async { Ok(stop_reply(v2::WorkloadState::Stopping)) },
                |_| async { Ok(status_reply(v2::WorkloadState::NotFound)) },
            )
            .await
            .unwrap();
        local.await.unwrap();
        let reply = drain.stop_action("app").err().unwrap();
        assert_eq!(
            reply.workload_status.unwrap().workload_state(),
            v2::WorkloadState::NotFound
        );
    }

    #[tokio::test]
    async fn start_reconciles_a_recovered_native_stop_without_a_second_stop() {
        let drain = WorkloadDrain::default();
        drain.start_for_test("app");
        drain
            .stop_action("app")
            .unwrap()
            .stop(
                |_| async { Ok(stop_reply(v2::WorkloadState::Stopping)) },
                |_| async { Ok(status_reply(v2::WorkloadState::Stopping)) },
            )
            .await
            .unwrap();

        let recovered = tokio::sync::Notify::new();
        let mut restart = std::pin::pin!(drain.start(Arc::from("app")).unwrap().start(
            async {
                Ok(v2::WorkloadStartResponse {
                    workload_status: stop_reply(v2::WorkloadState::Running).workload_status,
                })
            },
            |_| async { panic!("restart does not stop the workload") },
            |_| async {
                recovered.notified().await;
                Ok(status_reply(v2::WorkloadState::NotFound))
            },
        ));
        assert!(futures_util::poll!(&mut restart).is_pending());
        assert!(drain.start(Arc::from("app")).is_err());
        recovered.notify_one();
        assert_eq!(
            restart
                .await
                .unwrap()
                .workload_status
                .unwrap()
                .workload_state(),
            v2::WorkloadState::Running
        );
    }

    #[tokio::test]
    async fn stop_during_restart_status_retries_native_teardown_once() {
        let drain = WorkloadDrain::default();
        drain.start_for_test("app");
        drain
            .stop_action("app")
            .unwrap()
            .stop(
                |_| async { Ok(stop_reply(v2::WorkloadState::Stopping)) },
                |_| async { Ok(status_reply(v2::WorkloadState::Stopping)) },
            )
            .await
            .unwrap();

        let checked = tokio::sync::Notify::new();
        let status = Cell::new(v2::WorkloadState::Stopping);
        let mut restart = std::pin::pin!(drain.start(Arc::from("app")).unwrap().start(
            async { panic!("operator stopped the restart") },
            |_| async {
                assert_eq!(
                    status.replace(v2::WorkloadState::NotFound),
                    v2::WorkloadState::Stopping
                );
                Ok(stop_reply(v2::WorkloadState::Stopping))
            },
            |_| async {
                if status.get() == v2::WorkloadState::Stopping {
                    checked.notified().await;
                }
                Ok(status_reply(status.get()))
            },
        ));
        assert!(futures_util::poll!(&mut restart).is_pending());
        let reply = drain.stop_action("app").err().unwrap();
        assert_eq!(
            reply.workload_status.unwrap().workload_state(),
            v2::WorkloadState::Stopping
        );
        checked.notify_one();
        let error = restart.await.unwrap_err();
        assert!(matches!(
            error.downcast_ref::<StartRefusal>().unwrap().reason,
            StartRefusalType::Stopping
        ));
        assert_eq!(status.get(), v2::WorkloadState::NotFound);
    }

    #[tokio::test(start_paused = true)]
    async fn http_stays_open_until_the_operator_learns_of_drain_and_routes_expire() {
        let (stop_http, stopping) = tokio::sync::watch::channel(false);
        let probes = ProbeState::default();
        let drain = WorkloadDrain::default();
        let pools = test_pools();
        let delay = Duration::from_secs(5);
        drain.start_for_test("app");
        let mut shutdown = std::pin::pin!(stop_combined_after(
            async { Ok(()) },
            std::future::pending(),
            std::future::pending(),
            async { Ok(()) },
            async { Ok(()) },
            async { Ok(()) },
            Shutdown {
                stop_http,
                probes: &probes,
                workload_drain: &drain,
                pools: &pools,
                delay,
                budget: shutdown_budget(300, delay).unwrap(),
            },
        ));
        assert!(futures_util::poll!(&mut shutdown).is_pending());
        tokio::time::advance(delay).await;
        assert!(futures_util::poll!(&mut shutdown).is_pending());
        assert!(!*stopping.borrow());
        let mut response = status_reply(v2::WorkloadState::Running);
        drain.report_status(&mut response);
        assert_eq!(
            response.workload_status.unwrap().workload_state(),
            v2::WorkloadState::Stopping
        );
        assert!(futures_util::poll!(&mut shutdown).is_pending());
        tokio::time::advance(delay - Duration::from_millis(1)).await;
        assert!(futures_util::poll!(&mut shutdown).is_pending());
        assert!(!*stopping.borrow());
        tokio::time::advance(Duration::from_millis(1)).await;
        shutdown.await.unwrap();
        assert!(*stopping.borrow());
    }

    struct FailedPhases(std::sync::mpsc::Sender<String>);

    impl tracing::field::Visit for &FailedPhases {
        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            if field.name() == "phase" {
                self.0.send(value.to_owned()).unwrap();
            }
        }

        fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
    }

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for FailedPhases {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            if *event.metadata().level() == tracing::Level::ERROR {
                let mut visitor = self;
                event.record(&mut visitor);
            }
        }
    }

    async fn shutdown_failures(
        drain: &WorkloadDrain,
        ingress: impl Future<Output = anyhow::Result<()>>,
        control: impl Future<Output = anyhow::Result<()>>,
        host: impl Future<Output = anyhow::Result<()>>,
    ) -> (anyhow::Error, Vec<String>) {
        use tracing_subscriber::layer::SubscriberExt as _;

        let (send, phases) = std::sync::mpsc::channel();
        // Keep other test threads from disabling these events in tracing's cache.
        let _other = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
        let _guard = tracing::subscriber::set_default(
            tracing_subscriber::registry().with(FailedPhases(send)),
        );
        let delay = Duration::from_secs(5);
        let error = stop_combined_after(
            async { Ok(()) },
            std::future::pending(),
            std::future::pending(),
            ingress,
            async { Ok(()) },
            stop_native_after_control(control, host),
            Shutdown {
                stop_http: tokio::sync::watch::channel(false).0,
                probes: &ProbeState::default(),
                workload_drain: drain,
                pools: &test_pools(),
                delay,
                budget: shutdown_budget(18, delay).unwrap(),
            },
        )
        .await
        .unwrap_err();
        (error, phases.try_iter().collect())
    }

    #[tokio::test(start_paused = true)]
    async fn host_stop_after_control_failure_reports_both_errors() {
        let control_returned = Cell::new(false);
        let (error, phases) = shutdown_failures(
            &WorkloadDrain::default(),
            async { Ok(()) },
            async {
                control_returned.set(true);
                Err(std::io::Error::other("control failed").into())
            },
            async {
                assert!(control_returned.get());
                anyhow::bail!("host stop failed")
            },
        )
        .await;
        assert!(error.is::<std::io::Error>());
        assert_eq!(phases, ["control shutdown", "host stop"]);
    }

    #[tokio::test(start_paused = true)]
    async fn host_stop_timeout_after_control_failure_returns_deadline_error() {
        let (error, phases) = shutdown_failures(
            &WorkloadDrain::default(),
            async { Ok(()) },
            async { Err(std::io::Error::other("control failed").into()) },
            std::future::pending(),
        )
        .await;
        assert!(error.is::<tokio::time::error::Elapsed>());
        assert_eq!(phases, ["control shutdown", "native cleanup"]);
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_logs_http_drain_and_commit_wait_timeouts() {
        let drain = WorkloadDrain::default();
        let _commit = drain.admit_commit().unwrap();
        let (error, phases) =
            shutdown_failures(&drain, std::future::pending(), async { Ok(()) }, async {
                Ok(())
            })
            .await;
        assert!(error.is::<tokio::time::error::Elapsed>());
        assert_eq!(phases, ["http drain", "commit wait"]);
    }

    #[tokio::test(start_paused = true)]
    async fn held_commit_leaves_time_to_stop_a_resident_workload() {
        let (stop_http, _) = tokio::sync::watch::channel(false);
        let probes = ProbeState::default();
        let drain = WorkloadDrain::default();
        let pools = test_pools();
        let delay = Duration::from_secs(5);
        let commit = drain.admit_commit().unwrap();
        drain.start_for_test("app");
        let error = stop_combined_after(
            async { Ok(()) },
            std::future::pending(),
            std::future::pending(),
            async {
                let reply = drain.stop_action("app").err().unwrap();
                assert_eq!(
                    reply.workload_status.unwrap().workload_state(),
                    v2::WorkloadState::Stopping
                );
                Ok(())
            },
            drain.stop_residents(
                |_| async {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    Ok(stop_reply(v2::WorkloadState::Stopping))
                },
                |_| async { Ok(status_reply(v2::WorkloadState::NotFound)) },
            ),
            async { Ok(()) },
            Shutdown {
                stop_http,
                probes: &probes,
                workload_drain: &drain,
                pools: &pools,
                delay,
                budget: shutdown_budget(18, delay).unwrap(),
            },
        )
        .await
        .unwrap_err();
        drop(commit);
        assert!(error.is::<tokio::time::error::Elapsed>());
        let reply = drain.stop_action("app").err().unwrap();
        assert_eq!(
            reply.workload_status.unwrap().workload_state(),
            v2::WorkloadState::NotFound
        );
    }

    #[tokio::test(start_paused = true)]
    async fn plugin_cleanup_waits_for_a_blocked_operator_stop_at_the_minimum_bound() {
        let (stop_http, _) = tokio::sync::watch::channel(false);
        let probes = ProbeState::default();
        let drain = WorkloadDrain::default();
        let pools = test_pools();
        let delay = Duration::from_secs(5);
        let budget = shutdown_budget(18, delay).unwrap();
        drain.start_for_test("app");
        let mut operator = drain.stop_action("app").unwrap();
        let mut unbind = std::pin::pin!(operator.stop(
            |_| std::future::pending(),
            |_| async { panic!("unbind is still blocked") },
        ));
        assert!(futures_util::poll!(&mut unbind).is_pending());

        let started = Instant::now();
        let stopping_control = Cell::new(false);
        let result = stop_combined_after(
            async { Ok(()) },
            std::future::pending(),
            std::future::pending(),
            async { Ok(()) },
            drain.stop_residents(|_| std::future::pending(), |_| std::future::pending()),
            stop_native_after_control(
                async {
                    stopping_control.set(true);
                    unbind.await.map(|_| ())
                },
                async { panic!("control still owns the blocked stop") },
            ),
            Shutdown {
                stop_http,
                probes: &probes,
                workload_drain: &drain,
                pools: &pools,
                delay,
                budget,
            },
        )
        .await;
        assert!(stopping_control.get());
        assert!(result.unwrap_err().is::<tokio::time::error::Elapsed>());
        assert_eq!(started.elapsed(), budget);
    }

    #[tokio::test]
    async fn local_teardown_allows_native_recovery_while_another_stop_is_pending() {
        let drain = WorkloadDrain::default();
        let starting = drain.start(Arc::from("app")).unwrap();
        drain.start_for_test("other");
        drain.begin_drain();
        assert!(drain.start(Arc::from("new-app")).is_err());
        let failed = tokio::sync::Notify::new();
        let finish_other = tokio::sync::Notify::new();
        let (failed_wait, other_wait) = (&failed, &finish_other);
        let mut local = std::pin::pin!(drain.stop_residents(
            |id| {
                let app_failed = id == "app";
                async move {
                    if app_failed {
                        return Err(anyhow::anyhow!("unbind failed"));
                    }
                    other_wait.notified().await;
                    Ok(stop_reply(v2::WorkloadState::Stopping))
                }
            },
            |id| {
                let app_failed = id == "app";
                async move {
                    let state = if app_failed {
                        failed_wait.notified().await;
                        v2::WorkloadState::Stopping
                    } else {
                        v2::WorkloadState::NotFound
                    };
                    Ok(status_reply(state))
                }
            },
        ));
        assert!(futures_util::poll!(&mut local).is_pending());
        drop(starting);
        assert!(futures_util::poll!(&mut local).is_pending());

        let reply = drain
            .stop_action("app")
            .err()
            .expect("local stop owns workload");
        assert_eq!(
            reply.workload_status.unwrap().workload_state(),
            v2::WorkloadState::Stopping
        );
        failed.notify_one();
        assert!(futures_util::poll!(&mut local).is_pending());
        let mut retry = drain
            .stop_action("app")
            .expect("operator can retry native cleanup");
        retry
            .stop(
                |_| async { Ok(stop_reply(v2::WorkloadState::Stopping)) },
                |_| async { Ok(status_reply(v2::WorkloadState::NotFound)) },
            )
            .await
            .unwrap();
        let reply = drain
            .stop_action("app")
            .err()
            .expect("native cleanup removed workload");
        assert_eq!(
            reply.workload_status.unwrap().workload_state(),
            v2::WorkloadState::NotFound
        );
        let reply = drain
            .stop_action("other")
            .err()
            .expect("local stop still owns workload");
        assert_eq!(
            reply.workload_status.unwrap().workload_state(),
            v2::WorkloadState::Stopping
        );
        finish_other.notify_one();
        assert!(local.await.is_err());
    }
}
