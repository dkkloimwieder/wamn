//! Provision and delete event streams.

use crate::events::stream_config_matches;
use anyhow::{Context as _, ensure};
use async_nats::jetstream::{
    Context, ErrorCode,
    context::{GetStreamError, GetStreamErrorKind},
    stream::{Config, Stream},
};
use wamn_registry::{Triple, name};

pub(crate) async fn lookup(context: &Context, name: &str) -> anyhow::Result<Option<Stream>> {
    match context.get_stream(name).await {
        Ok(stream) => Ok(Some(stream)),
        Err(error) if lookup_requires_members(&error) => Ok(None),
        Err(error) => Err(error).with_context(|| format!("look up event stream {name}")),
    }
}

fn lookup_requires_members(error: &GetStreamError) -> bool {
    matches!(
        error.kind(),
        GetStreamErrorKind::JetStream(error) if matches!(
            error.error_code(),
            ErrorCode::STREAM_NOT_FOUND | ErrorCode::JETSTREAM_NOT_ENABLED_FOR_ACCOUNT
        )
    )
}

pub(crate) fn validate(expected: &Config, actual: &Config) -> anyhow::Result<()> {
    ensure!(
        expected.num_replicas == actual.num_replicas,
        "event stream {} has {} replicas, expected {}",
        expected.name,
        actual.num_replicas,
        expected.num_replicas
    );
    ensure!(
        stream_config_matches(expected, actual),
        "event stream {} differs from its complete declaration",
        expected.name
    );
    Ok(())
}

/// Delete both event streams of a project deployment and return the names of the deleted streams.
pub async fn delete_project(context: &Context, target: &Triple) -> anyhow::Result<Vec<String>> {
    let (org, project, env) = (&target.org, &target.project, &target.env);
    let mut deleted = Vec::new();
    for stream in [
        name::stream_name(org, project, env),
        name::topic_stream_name(org, project, env),
    ] {
        if delete(context, &stream).await? {
            deleted.push(stream);
        }
    }
    Ok(deleted)
}

/// Delete one stream. An absent stream already satisfies deletion.
async fn delete(context: &Context, name: &str) -> anyhow::Result<bool> {
    match context.delete_stream(name).await {
        Ok(_) => Ok(true),
        Err(error) if matches!(error.kind(), GetStreamErrorKind::JetStream(error) if error.error_code() == ErrorCode::STREAM_NOT_FOUND) => {
            Ok(false)
        }
        Err(error) => Err(error).with_context(|| format!("delete stream {name}")),
    }
}

#[cfg(test)]
mod tests {
    use async_nats::jetstream::Error;
    use serde_json::json;

    use super::{ErrorCode, GetStreamError, GetStreamErrorKind, lookup_requires_members};

    #[test]
    fn only_missing_stream_or_inactive_account_requires_member_connections() -> anyhow::Result<()> {
        for (status, code, expected) in [
            (404, ErrorCode::STREAM_NOT_FOUND, true),
            (503, ErrorCode::JETSTREAM_NOT_ENABLED_FOR_ACCOUNT, true),
            (404, ErrorCode::STREAM_NAME_EXIST, false),
        ] {
            let response: Error = serde_json::from_value(json!({"code": status, "err_code": code}))?;
            let error = GetStreamError::new(GetStreamErrorKind::JetStream(response));
            assert_eq!(lookup_requires_members(&error), expected, "{error}");
        }
        assert!(!lookup_requires_members(&GetStreamError::new(
            GetStreamErrorKind::Request
        )));
        Ok(())
    }
}
