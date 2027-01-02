//! Map authenticated control routes to platform journal commands.

use wamn_identity_protocol::PrincipalId;
use wamn_platform_install::platform_event::EventType;
pub(crate) use wamn_platform_install::platform_event::{Command, Outcome, record};

fn event_type(operation: &str) -> Option<EventType> {
    Some(match operation {
        "registry_token.issue" => EventType::RegistryTokenIssue,
        "env.configure" => EventType::EnvApply,
        "project_env.deactivate" => EventType::ProjectEnvDeactivate,
        "project_env.restore" => EventType::ProjectEnvRestore,
        "app.deploy" => EventType::Deploy,
        "app.rollback" => EventType::Rollback,
        "schema.apply" => EventType::SchemaApply,
        "schema.reset" => EventType::SchemaReset,
        "capture_gap.recover" | "capture_gap.close" => EventType::CaptureGapRepair,
        _ => return None,
    })
}

pub(crate) fn command(
    operation: &str,
    principal_id: PrincipalId,
    input: &serde_json::Value,
) -> Option<Command> {
    let event_type = event_type(operation)?;
    Some(Command {
        id: uuid::Uuid::new_v4(),
        event_type,
        principal_id,
        env: input["env"].as_str().and_then(|env| env.parse().ok()),
        project: input["project"]
            .as_str()
            .and_then(|project| project.parse().ok()),
        app: input["app"].as_str().and_then(|app| app.parse().ok()),
        package_digest: input["release"]
            .as_str()
            .and_then(|digest| digest.parse().ok()),
        helm_revision: input["revision"]
            .as_u64()
            .and_then(|rev| i32::try_from(rev).ok()),
    })
}

#[cfg(test)]
mod tests;
