//! Each frame calls the attachment once as the configured principal.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::Context as _;
use chrono::SecondsFormat;
use serde_json::json;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use wamn_app::ingress::{AuthenticatedCaller, CredentialType};

use crate::config::{DeviceConfig, SerialConfig};
use crate::operation::EdgeOperation;
use crate::release::EdgeRelease;
use crate::serial::{self, CapturedFrame};

/// A running device loop.
#[derive(Debug)]
pub struct DeviceLoop {
    task: JoinHandle<()>,
    dropped: Arc<AtomicU64>,
    failed: Arc<AtomicU64>,
}

impl DeviceLoop {
    /// The dropped frame and failed call counters for the status socket.
    pub(crate) fn status_counters(&self) -> (Arc<AtomicU64>, Arc<AtomicU64>) {
        (Arc::clone(&self.dropped), Arc::clone(&self.failed))
    }

    /// Wait for the loop to end. A call in flight finishes first. Frames that
    /// still wait are lost.
    pub async fn join(self) {
        if let Err(error) = self.task.await {
            tracing::warn!(%error, "the device loop failed");
        }
    }
}

/// Make sure of the device of `config` against the release, open its port, and run
/// the loop until `stopped` turns true.
///
/// Refuses routes outside the role's permissions, read routes, and routes
/// with an idempotency key.
pub fn start(
    config: &DeviceConfig,
    serial: &SerialConfig,
    release: &EdgeRelease,
    delivery: Arc<EdgeOperation>,
    stopped: watch::Receiver<bool>,
) -> anyhow::Result<DeviceLoop> {
    let caller = AuthenticatedCaller::new(
        config.attachment.clone(),
        config.principal,
        CredentialType::QueuedService,
        false,
        release
            .grants()
            .permissions(std::slice::from_ref(&config.role))
            .iter()
            .map(|permission| wamn_package::sealed_operation_reference(permission).to_owned())
            .collect(),
        Some(config.role.as_str().into()),
    );
    let manifest = release.release().manifest();
    let target = manifest
        .attachment(&config.attachment)
        .context("device attachment is missing")?;
    let route = manifest
        .route(&target.package_id, &target.component, &target.operation)
        .context("device route is missing")?;
    let fact = release
        .components()
        .iter()
        .find_map(|component| component.operations.get(&target.operation))
        .context("device operation is missing")?;
    wamn_app::native_routes::authorize_registered_operation(
        Some(&caller),
        fact.registered_operation.as_ref(),
    )?;
    anyhow::ensure!(
        !route.type_.is_read(),
        "{} is a {:?} route; the device loop calls a route that changes records",
        config.attachment,
        route.type_
    );
    if let Some(field) = &route.idempotency {
        anyhow::bail!(
            "{} names the idempotency key {field}; device calls do not use claims",
            config.attachment
        );
    }
    let port = serial::open(serial, config.max_waiting_frames).context("open the device")?;
    let attachment = config.attachment.clone();
    let failed = Arc::new(AtomicU64::new(0));
    let task = tokio::spawn(run(
        attachment,
        caller,
        delivery,
        port.frames,
        Arc::clone(&failed),
        stopped,
    ));
    Ok(DeviceLoop {
        task,
        dropped: port.dropped,
        failed,
    })
}

async fn run(
    attachment: wamn_package::canonical_name::CanonicalName,
    caller: AuthenticatedCaller,
    delivery: Arc<EdgeOperation>,
    mut frames: mpsc::Receiver<CapturedFrame>,
    failed: Arc<AtomicU64>,
    mut stopped: watch::Receiver<bool>,
) {
    loop {
        let frame = tokio::select! {
            biased;
            _ = stopped.wait_for(|stopped| *stopped) => {
                frames.close();
                let waiting = frames.len();
                if waiting > 0 {
                    tracing::warn!(%attachment, waiting, "the stop loses the waiting frames");
                }
                return;
            }
            frame = frames.recv() => frame,
        };
        let Some(frame) = frame else {
            tracing::warn!(%attachment, "the device port closed; the device loop ends");
            return;
        };
        let request_id = uuid::Uuid::new_v4().to_string();
        let captured_at = frame
            .captured_at
            .to_rfc3339_opts(SecondsFormat::Micros, true);
        let input = json!([{
            "request_id": request_id,
            "value": {"frame": frame.text, "captured_at": captured_at},
        }]);
        if let Err(error) = delivery
            .device_call(caller.clone(), &request_id, &input)
            .await
        {
            failed.fetch_add(1, Ordering::Relaxed);
            tracing::warn!(%request_id, %error, "device call failed");
        }
    }
}
