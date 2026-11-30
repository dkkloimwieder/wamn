use serde_json::json;
use wamn_identity_protocol::PlatformComponent;
use wamn_platform_install::platform_event::EventType;

use super::command;

#[test]
fn maps_environment_configuration_to_a_platform_command() -> anyhow::Result<()> {
    let actor = PlatformComponent::Provisioning.principal_id();
    let input = json!({"env": "dev", "project": "stock"});
    let command = command("env.configure", actor, &input)
        .expect("environment configuration has a platform command");

    assert!(matches!(command.event_type, EventType::EnvApply));
    assert_eq!(command.principal_id, actor);
    assert_eq!(command.env, Some("dev".parse()?));
    assert_eq!(command.project, Some("stock".parse()?));
    Ok(())
}
