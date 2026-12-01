//! Provision and delete event streams.

use crate::events::{source_stream_config, stream_config_matches};
use anyhow::{Context as _, ensure};
use async_nats::jetstream::Context;
use wamn_registry::Triple;

/// Create the event stream with the caller's provisioning credential.
/// An existing stream must match its declaration.
pub async fn provision(context: &Context, target: &Triple) -> anyhow::Result<()> {
    let source_config = source_stream_config(target);
    let source = context
        .get_or_create_stream(source_config.clone())
        .await
        .context("provision the environment source stream")?;
    ensure!(
        stream_config_matches(&source_config, &source.cached_info().config),
        "source stream {} differs from its complete declaration",
        source_config.name
    );
    Ok(())
}

/// Delete one stream. An absent stream already satisfies deletion.
pub async fn delete(context: &Context, name: &str) -> anyhow::Result<bool> {
    use async_nats::jetstream::{ErrorCode, context::GetStreamErrorKind};
    match context.delete_stream(name).await {
        Ok(_) => Ok(true),
        Err(error) if matches!(error.kind(), GetStreamErrorKind::JetStream(error) if error.error_code() == ErrorCode::STREAM_NOT_FOUND) => {
            Ok(false)
        }
        Err(error) => Err(error).with_context(|| format!("delete stream {name}")),
    }
}
