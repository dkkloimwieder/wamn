//! Workload identity policy around the runtime's default OCI start.

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::Context as _;
use futures_util::stream::{FuturesUnordered, StreamExt as _};
use wash_runtime::host::{Host, HostApi as _};
use wash_runtime::types::{WorkloadState, WorkloadStatus, WorkloadStopResponse};
use wash_runtime::washlet::{HostCommandHandler, HostControlDefaults, types::v2};

pub(super) struct Commands {
    pub drain: Arc<WorkloadDrain>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Owner {
    Starting,
    CancelStart,
    Resident,
    OperatorStop,
    RetryStop,
}

#[derive(Debug, Default)]
struct WorkloadAdmission {
    draining: bool,
    workloads: BTreeMap<Arc<str>, Owner>,
    operator_stops: BTreeMap<Arc<str>, bool>,
}

/// Owns each workload from admission through teardown.
#[derive(Default)]
pub(super) struct WorkloadDrain {
    state: tokio::sync::watch::Sender<WorkloadAdmission>,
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
                    state.operator_stops.remove(&self.id);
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
                state.operator_stops.remove(&self.id);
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
            } else if state.workloads.contains_key(&id) {
                Some(StartRefusalType::AlreadyExists)
            } else {
                state.workloads.insert(Arc::clone(&id), Owner::Starting);
                return true;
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
            let mut changed = false;
            if let Some(acknowledged) = state.operator_stops.get_mut(id) {
                changed = !*acknowledged;
                *acknowledged = true;
                found = true;
            }
            if let Some((key, owner)) = state.workloads.get_key_value(id) {
                found = true;
                let next = match *owner {
                    Owner::Starting => Owner::CancelStart,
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
                    _ => return changed,
                };
                *state.workloads.get_mut(id).expect("stop found workload") = next;
                return true;
            }
            changed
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

    pub(super) fn begin_drain(&self) {
        self.state.send_modify(|state| {
            state.draining = true;
            state.operator_stops = state
                .workloads
                .iter()
                .filter(|(_, owner)| matches!(owner, Owner::Resident | Owner::Starting))
                .map(|(id, _)| (Arc::clone(id), false))
                .collect();
        });
    }

    pub(super) async fn stop_workloads(&self, host: &Host) -> anyhow::Result<()> {
        self.stop_residents(async |id: Arc<str>| {
            host.workload_stop(wash_runtime::types::WorkloadStopRequest {
                workload_id: id.to_string(),
            })
            .await?;
            Ok(())
        })
        .await
    }

    async fn stop_residents(
        &self,
        stop: impl AsyncFn(Arc<str>) -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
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
            residents.extend(
                state
                    .workloads
                    .extract_if(.., |_, owner| *owner == Owner::Resident)
                    .map(|(id, _)| id),
            );
        });
        let mut stops: FuturesUnordered<_> = residents.into_iter().map(|id| stop(id)).collect();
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

    pub(super) async fn wait_for_operator_stops(&self) -> anyhow::Result<()> {
        self.state
            .subscribe()
            .wait_for(|state| {
                state
                    .operator_stops
                    .values()
                    .all(|acknowledged| *acknowledged)
            })
            .await?;
        Ok(())
    }
}

#[async_trait::async_trait]
impl HostCommandHandler for Commands {
    async fn start(
        &self,
        defaults: &HostControlDefaults,
        request: v2::WorkloadStartRequest,
    ) -> anyhow::Result<v2::WorkloadStartResponse> {
        let workload = request.workload.as_ref().context("start has no workload")?;
        let components = workload
            .wit_world
            .as_ref()
            .map_or_default(|world| &world.components[..]);
        for component in components {
            wamn_oci_reference::validate_component_start_reference(&component.image)?;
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

    async fn stop(
        &self,
        defaults: &HostControlDefaults,
        request: v2::WorkloadStopRequest,
    ) -> anyhow::Result<v2::WorkloadStopResponse> {
        let mut owner = match self.drain.stop_action(&request.workload_id) {
            Ok(owner) => owner,
            Err(reply) => return Ok(reply),
        };
        owner
            .stop(
                move |_| defaults.stop(request),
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
        let mut local = std::pin::pin!(
            drain.stop_residents(async |_| { panic!("operator owns the native stop") })
        );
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
        drain.wait_for_operator_stops().await.unwrap();
        let reply = drain.stop_action("app").err().unwrap();
        assert_eq!(
            reply.workload_status.unwrap().workload_state(),
            v2::WorkloadState::NotFound
        );
    }

    #[tokio::test]
    async fn local_teardown_retains_ownership_and_accepts_operator_stops() {
        let drain = WorkloadDrain::default();
        let starting = drain.start(Arc::from("app")).unwrap();
        drain.begin_drain();
        assert!(drain.start(Arc::from("new-app")).is_err());
        let finish = tokio::sync::Notify::new();
        let mut local = std::pin::pin!(drain.stop_residents(async |_| {
            finish.notified().await;
            Ok(())
        }));
        assert!(futures_util::poll!(&mut local).is_pending());
        drop(starting);
        assert!(futures_util::poll!(&mut local).is_pending());

        for _ in 0..2 {
            let response = drain
                .stop_action("app")
                .err()
                .expect("local drain owns the stop");
            let status = response.workload_status.unwrap();
            assert_eq!(status.workload_id, "app");
            assert_eq!(status.workload_state(), v2::WorkloadState::Stopping);
        }
        drain.wait_for_operator_stops().await.unwrap();
        finish.notify_one();
        local.await.unwrap();
    }
}
