//! The device loop: each frame of the device is one call of one attachment's
//! operation, one claim and one sample.
//!
//! The loop calls as the fixed local principal that the configuration names,
//! with the permissions of its role in the release grants (spec 4.4). Each
//! frame gets a new sample key, which is the request id and so the caller key
//! of its one request element. The input is `[{"request_id", "value": {"frame",
//! "captured_at"}}]`. Calls run one at a time. A completed request element stores its
//! `value` as the sample, in the transaction that completes its claim.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::Context as _;
use chrono::{SecondsFormat, Utc};
use serde_json::json;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use wamn_app::ingress::{AuthenticatedCaller, CredentialType};

use crate::config::DeviceConfig;
use crate::operation::EdgeOperation;
use crate::release::EdgeRelease;
use crate::samples::SampleStore;
use crate::serial;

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

    /// Wait for the loop to end. A call in flight finishes first.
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
/// with an idempotency key. The loop uses each frame's request id as its key.
pub fn start(
    config: &DeviceConfig,
    release: &EdgeRelease,
    delivery: Arc<EdgeOperation>,
    samples: SampleStore,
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
            "{} names the idempotency key {field}; the device loop keys each frame by its \
             request_id",
            config.attachment
        );
    }
    let port = serial::open(&config.serial).context("open the device")?;
    let attachment = config.attachment.clone();
    let failed = Arc::new(AtomicU64::new(0));
    let task = tokio::spawn(run(
        attachment,
        caller,
        delivery,
        samples,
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
    samples: SampleStore,
    mut frames: mpsc::Receiver<String>,
    failed: Arc<AtomicU64>,
    mut stopped: watch::Receiver<bool>,
) {
    loop {
        let frame = tokio::select! {
            frame = frames.recv() => frame,
            _ = stopped.wait_for(|stopped| *stopped) => return,
        };
        let Some(frame) = frame else {
            tracing::warn!(%attachment, "the device port closed; the device loop ends");
            return;
        };
        let sample_key = uuid::Uuid::new_v4().to_string();
        let captured_at = Utc::now().to_rfc3339_opts(SecondsFormat::Micros, true);
        let input = json!([{
            "request_id": sample_key,
            "value": {"frame": frame, "captured_at": captured_at},
        }]);
        match delivery
            .sample(caller.clone(), &sample_key, &captured_at, &input)
            .await
        {
            Ok(()) => {
                samples.notify_stored();
                tracing::debug!(%sample_key, "the device call stored its sample");
            }
            Err(error) => {
                failed.fetch_add(1, Ordering::Relaxed);
                tracing::warn!(%sample_key, %error, "device call failed");
            }
        }
    }
}
