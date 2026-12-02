//! Workload identity policy around the runtime's default OCI start.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use wash_runtime::host::{Host, HostApi as _};
use wash_runtime::washlet::{HostCommandHandler, HostControlDefaults, types::v2};

pub(super) struct Commands {
    pub drain: Arc<WorkloadDrain>,
}

/// How a workload participates in draining.
#[derive(Debug, Clone, Copy)]
enum WorkloadClass {
    Service,
    Component,
}

/// Tracks admission and the operator stops still needed during drain.
#[derive(Debug, Default)]
struct WorkloadAdmission {
    draining: bool,
    pending_stops: BTreeSet<String>,
    services: BTreeSet<String>,
    components: BTreeSet<String>,
}

impl WorkloadAdmission {
    /// Record a workload before starting it.
    ///
    /// # Errors
    /// Refuses new starts after draining begins.
    fn admit(&mut self, workload: &str, class: WorkloadClass) -> anyhow::Result<()> {
        anyhow::ensure!(!self.draining, "host is draining");
        self.pending_stops.insert(workload.to_owned());
        match class {
            WorkloadClass::Service => &mut self.services,
            WorkloadClass::Component => &mut self.components,
        }
        .insert(workload.to_owned());
        Ok(())
    }

    /// Forget a stopped workload or a failed start.
    fn stopped(&mut self, workload: &str) {
        self.pending_stops.remove(workload);
        self.services.remove(workload);
        self.components.remove(workload);
    }

    /// Acknowledge the operator stop while deferring component teardown.
    fn defer_component_stop(&mut self, workload: &str) -> bool {
        if self.draining && self.components.contains(workload) {
            self.pending_stops.remove(workload);
            true
        } else {
            false
        }
    }

    /// Refuse subsequent starts.
    fn begin_drain(&mut self) {
        self.draining = true;
    }

    /// Services that must stop before HTTP drains.
    fn services(&self) -> &BTreeSet<String> {
        &self.services
    }

    /// Whether the host has started draining.
    fn is_draining(&self) -> bool {
        self.draining
    }

    /// Whether every workload has received its operator stop.
    fn operator_stops_complete(&self) -> bool {
        self.pending_stops.is_empty()
    }

    /// Components retained until HTTP requests finish.
    fn components(&self) -> &BTreeSet<String> {
        &self.components
    }
}

/// Keep control alive until the operator requests every workload's stop.
/// Native ingress shutdown also shuts down the attached control loop.
#[derive(Default)]
pub(super) struct WorkloadDrain {
    state: tokio::sync::watch::Sender<WorkloadAdmission>,
}

impl WorkloadDrain {
    fn admit(&self, workload: &str, service: bool) -> anyhow::Result<()> {
        let class = if service {
            WorkloadClass::Service
        } else {
            WorkloadClass::Component
        };
        let mut result = Ok(());
        self.state
            .send_modify(|state| result = state.admit(workload, class));
        result
    }

    fn stopped(&self, workload: &str) {
        self.state.send_modify(|state| state.stopped(workload));
    }

    fn defer_component_stop(&self, workload: &str) -> Option<v2::WorkloadStopResponse> {
        let mut deferred = false;
        self.state
            .send_modify(|state| deferred = state.defer_component_stop(workload));
        // Native component stop closes instance pools and can interrupt active
        // HTTP calls. Acknowledge the request now, but retain the workload for
        // teardown after ingress drains. Repeated stops receive the same reply.
        deferred.then(|| {
            wash_runtime::types::WorkloadStopResponse {
                workload_status: wash_runtime::types::WorkloadStatus {
                    workload_id: workload.to_owned(),
                    workload_state: wash_runtime::types::WorkloadState::Stopping,
                    message: "Waiting for HTTP requests to drain".to_owned(),
                },
            }
            .into()
        })
    }

    /// Stop components only after the caller's HTTP drain completes.
    pub async fn stop_components(
        &self,
        host: &Host,
        drained: impl std::future::Future<Output = ()>,
    ) -> anyhow::Result<()> {
        drained.await;
        let components = self.state.borrow().components().clone();
        for workload_id in components {
            host.workload_stop(wash_runtime::types::WorkloadStopRequest {
                workload_id: workload_id.clone(),
            })
            .await?;
            self.stopped(&workload_id);
        }
        Ok(())
    }

    pub async fn stop(&self, host: &Host, bound: Duration) -> anyhow::Result<()> {
        self.state.send_modify(WorkloadAdmission::begin_drain);
        let services = self.state.borrow().services().clone();
        let mut state = self.state.subscribe();
        tokio::time::timeout(bound, async {
            // Workload stop aborts the service supervisor, including its restart
            // loop. Host::stop alone stops plugins, not running service tasks.
            for workload_id in services.iter().map(String::as_str) {
                host.workload_stop(wash_runtime::types::WorkloadStopRequest {
                    workload_id: workload_id.to_owned(),
                })
                .await?;
            }
            // A local stop does not release the operator's finalizer. Keep
            // control alive for the operator's own stop, within the same bound.
            state
                .wait_for(WorkloadAdmission::operator_stops_complete)
                .await?;
            anyhow::Ok(())
        })
        .await
        .context("workloads did not receive operator stops within the drain bound")?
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
        let workload_id = request.workload_id.clone();
        self.drain.admit(&workload_id, workload.service.is_some())?;
        let mut draining = self.drain.state.subscribe();
        // The runtime still owns reservations, pulls, verification, compilation and stop races.
        let result = tokio::select! {
            biased;
            _ = draining.wait_for(WorkloadAdmission::is_draining) => {
                Err(anyhow::anyhow!("host is draining"))
            }
            result = defaults.start(request) => result,
        };
        if result.is_err() {
            self.drain.stopped(&workload_id);
        }
        result
    }

    async fn stop(
        &self,
        defaults: &HostControlDefaults,
        request: v2::WorkloadStopRequest,
    ) -> anyhow::Result<v2::WorkloadStopResponse> {
        let workload = request.workload_id.clone();
        if let Some(response) = self.drain.defer_component_stop(&workload) {
            return Ok(response);
        }
        let result = defaults.stop(request).await?;
        self.drain.stopped(&workload);
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn drain_waits_for_operator_stop_and_refuses_restarts() {
        use wash_runtime::types::{
            Workload, WorkloadStartRequest, WorkloadState, WorkloadStatusRequest,
        };

        let host = Host::builder().build().unwrap();
        for workload_id in ["service", "http"] {
            let started = host
                .workload_start(WorkloadStartRequest {
                    workload_id: workload_id.into(),
                    workload: Workload {
                        namespace: "test".into(),
                        name: workload_id.into(),
                        owner: None,
                        annotations: std::collections::HashMap::new(),
                        service: None,
                        components: Vec::new(),
                        host_interfaces: Vec::new(),
                        volumes: Vec::new(),
                    },
                })
                .await
                .unwrap();
            assert_eq!(
                started.workload_status.workload_state,
                WorkloadState::Running
            );
        }
        let drain = WorkloadDrain::default();
        drain.admit("service", true).unwrap();
        drain.admit("http", false).unwrap();
        assert!(drain.defer_component_stop("http").is_none());
        let stopping = drain.stop(&host, Duration::from_secs(5));
        tokio::pin!(stopping);
        tokio::select! {
            biased;
            result = &mut stopping => panic!("operator has not stopped the workload: {result:?}"),
            () = tokio::task::yield_now() => {}
        }
        let status = host
            .workload_status(WorkloadStatusRequest {
                workload_id: "service".into(),
            })
            .await
            .unwrap();
        assert_eq!(
            status.workload_status.workload_state,
            WorkloadState::NotFound
        );
        assert!(drain.admit("service", true).is_err());
        assert!(drain.admit("new-http", false).is_err());
        // Local teardown completed, but a reply to the operator is still due.
        tokio::time::advance(Duration::from_secs(2)).await;
        tokio::select! {
            biased;
            result = &mut stopping => panic!("local stop must not stand in for an operator reply: {result:?}"),
            () = tokio::task::yield_now() => {}
        }
        drain.stopped("service");
        tokio::select! {
            biased;
            result = &mut stopping => panic!("operator has not stopped the component: {result:?}"),
            () = tokio::task::yield_now() => {}
        }
        assert!(drain.defer_component_stop("service").is_none());
        assert!(drain.defer_component_stop("unknown").is_none());
        for _ in 0..2 {
            let response = drain.defer_component_stop("http").unwrap();
            let status = response.workload_status.unwrap();
            assert_eq!(status.workload_id, "http");
            assert_eq!(status.workload_state(), v2::WorkloadState::Stopping);
        }
        stopping.await.unwrap();

        let (finished, in_flight) = tokio::sync::oneshot::channel();
        let teardown = drain.stop_components(&host, async { in_flight.await.unwrap() });
        tokio::pin!(teardown);
        tokio::select! {
            biased;
            result = &mut teardown => panic!("HTTP has not drained: {result:?}"),
            () = tokio::task::yield_now() => {}
        }
        let status = host
            .workload_status(WorkloadStatusRequest {
                workload_id: "http".into(),
            })
            .await
            .unwrap();
        assert_eq!(
            status.workload_status.workload_state,
            WorkloadState::Running
        );
        finished.send(()).unwrap();
        teardown.await.unwrap();
        let status = host
            .workload_status(WorkloadStatusRequest {
                workload_id: "http".into(),
            })
            .await
            .unwrap();
        assert_eq!(
            status.workload_status.workload_state,
            WorkloadState::NotFound
        );
    }

    #[tokio::test(start_paused = true)]
    async fn drain_ends_at_its_bound_when_operator_stop_never_arrives() {
        for (workload, service) in [("service", true), ("http", false)] {
            let host = Host::builder().build().unwrap();
            let drain = WorkloadDrain::default();
            drain.admit(workload, service).unwrap();
            let started = tokio::time::Instant::now();
            let _error = drain
                .stop(&host, Duration::from_secs(1))
                .await
                .expect_err("no operator stop arrived");
            assert_eq!(started.elapsed(), Duration::from_secs(1));
            assert!(drain.admit(workload, service).is_err());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn already_stopped_workloads_need_no_operator_reply() {
        let host = Host::builder().build().unwrap();
        let drain = WorkloadDrain::default();
        drain.admit("service", true).unwrap();
        drain.stopped("service");
        drain.admit("http", false).unwrap();
        drain.stopped("http");
        let started = tokio::time::Instant::now();
        drain.stop(&host, Duration::from_secs(1)).await.unwrap();
        assert_eq!(started.elapsed(), Duration::ZERO);
    }
}
