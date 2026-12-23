//! Resolve project integrations for application workload configuration.

pub(super) mod plan;
pub(crate) use plan::exports_satisfy;
use plan::{mode_satisfies, refuse};

use std::collections::BTreeMap;
use std::fmt;

use crate::app_chart::{binding::Binding, resolved_connection::ResolvedConnection};
use crate::env_sql_effects;
use crate::registry::lifecycle_lock::LifecycleLock;
use wamn_component_policy::PackageManifest;
use wamn_package::ComponentConnectionType;
use wamn_package::manifest::{ConnectionDeclaration, ConnectionMode};

use super::document::EnvDocument;

/// An apply refusal with the binding that caused it.
#[derive(Debug)]
pub struct BindingError {
    pub code: &'static str,
    pub context: String,
    source: Option<Box<dyn std::error::Error + Send + Sync>>,
}
impl fmt::Display for BindingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.context)
    }
}
impl std::error::Error for BindingError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_deref().map(|source| source as _)
    }
}
impl From<anyhow::Error> for BindingError {
    fn from(source: anyhow::Error) -> Self {
        Self {
            code: "connection_database_error",
            context: "read connection authority".into(),
            source: Some(source.into_boxed_dyn_error()),
        }
    }
}

/// Read project authority without creating or changing a connection.
pub(super) async fn analyse(
    system: &LifecycleLock,
    project: &LifecycleLock,
    document: &EnvDocument,
    packages: impl IntoIterator<Item = &PackageManifest>,
) -> Result<Vec<Binding>, BindingError> {
    let packages = packages.into_iter().collect::<Vec<_>>();
    let mut selected = BTreeMap::new();
    // Resolve only the integrations that the selected packages and their dependencies reference.
    let apps: Vec<_> = document
        .apps
        .iter()
        .filter(|(_, definition)| definition.current.is_some())
        .filter_map(|(app, definition)| {
            let app_packages = packages
                .iter()
                .copied()
                .filter(|package| definition.packages.contains(&package.package.id))
                .collect::<Vec<_>>();
            if app_packages.is_empty() {
                None
            } else {
                Some((app, definition, app_packages))
            }
        })
        .collect();
    let env_target = env_sql_effects::env_target(system, &document.triple()).await?;
    if matches!(&env_target, Some(None)) {
        return Err(refuse(
            "env_target_missing",
            format!(
                "environment {}/{} has no target",
                document.settings.org, document.settings.env
            ),
        ));
    }
    let env_target = env_target.flatten();
    for (name, version) in document.settings.integrations.iter().filter(|(name, _)| {
        apps.iter().any(|(_, definition, _)| {
            definition
                .connections
                .values()
                .any(|integration| integration.as_str() == *name)
        })
    }) {
        let connection = env_sql_effects::connection_binding(project, name)
            .await?
            .ok_or_else(|| refuse("connection_unavailable", name))?;
        let connection_target = connection.target.as_str();
        let env_target = env_target
            .as_deref()
            .ok_or_else(|| refuse("connection_unavailable", name))?;
        if connection_target != env_target {
            return Err(refuse(
                "connection_target_mismatch",
                format!(
                    "connection {name} target {connection_target} does not match environment {}/{} target {env_target}",
                    document.settings.org, document.settings.env
                ),
            ));
        }
        let row = env_sql_effects::integration_binding(
            system,
            &document.triple(),
            &document.settings.target,
            version.version,
            &connection,
        )
        .await?
        .ok_or_else(|| refuse("connection_unavailable", name))?;
        if row.local_only && row.placement == "cloud" {
            return Err(refuse(
                "local_only_connection_requires_local_target",
                format!("connection {name}: local_only connections belong to local targets"),
            ));
        }
        let runtime = row.runtime.as_str();
        let schema = row
            .schema
            .as_ref()
            .ok_or_else(|| refuse("integration_version_unpublished", name))?;
        let digest = row
            .digest
            .as_deref()
            .map(str::parse::<wamn_digest::Digest>)
            .transpose()
            .map_err(|error| {
                refuse(
                    "integration_digest_invalid",
                    format!("connection {name}: {error}"),
                )
            })?;
        if (runtime == "host" && version.version != 1)
            || (runtime == "wasm" && digest.is_none())
            || runtime == "native"
        {
            return Err(refuse("integration_version_unserved", name));
        }
        let mut parameters = connection.parameters.clone();
        let values = parameters
            .as_object_mut()
            .ok_or_else(|| refuse("connection_parameters_invalid", name))?;
        values.remove("auth");
        if !wamn_connection::administration::validates(&parameters, schema) {
            return Err(refuse("connection_parameters_invalid", name));
        }
        selected.insert(name.as_str(), (row, connection, digest));
    }
    application_bindings(apps, &selected)
}

/// Resolve application requirements against the selected active connections.
pub fn application_bindings<'a>(
    apps: impl IntoIterator<
        Item = (
            &'a wamn_registry::AppName,
            &'a super::document::AppSelection,
            Vec<&'a PackageManifest>,
        ),
    >,
    selected: &BTreeMap<
        &str,
        (
            super::database::IntegrationBinding,
            super::database::ConnectionBinding,
            Option<wamn_digest::Digest>,
        ),
    >,
) -> Result<Vec<Binding>, BindingError> {
    let mut bindings = Vec::new();
    for (app, definition, app_packages) in apps {
        let mut declarations: BTreeMap<
            wamn_package::canonical_name::CanonicalName,
            ConnectionDeclaration,
        > = BTreeMap::new();
        for package in &app_packages {
            for (name, declaration) in &package.connections {
                if let Some(previous) = declarations.insert(name.clone(), declaration.clone())
                    && previous != *declaration
                {
                    return Err(refuse(
                        "connection_declaration_conflict",
                        format!("{app}.{name}"),
                    ));
                }
            }
        }
        for name in definition.connections.keys() {
            if !declarations.contains_key(name.as_str()) {
                return Err(refuse("connection_undeclared", format!("{app}.{name}")));
            }
        }
        for (name, declaration) in declarations {
            let at = format!("{app}.{name}");
            let integration = definition
                .connections
                .get(name.as_str())
                .ok_or_else(|| refuse("connection_unbound", &at))?;
            let (row, connection, digest) = selected
                .get(integration.as_str())
                .ok_or_else(|| refuse("integration_version_missing", &at))?;
            let integration_type: wamn_registry::integration_code::IntegrationCode = row
                .integration_type
                .parse()
                .map_err(|error| refuse("integration_code_invalid", format!("{at}: {error}")))?;
            let exports = &row.exports;
            // Only the edge supplies device connections, even if an integration exports bytes.
            if ComponentConnectionType::from_import(&declaration.interface)
                == Some(ComponentConnectionType::Device)
                || !exports_satisfy(exports, std::slice::from_ref(&declaration.interface))
            {
                return Err(refuse("integration_import_unsatisfied", at));
            }
            let write_interfaces = &row.write_interfaces;
            if !mode_satisfies(declaration.mode, &declaration.interface, write_interfaces) {
                return Err(refuse("connection_read_imports_write_interface", at));
            }
            let runtime = row.runtime.as_str();
            let resolved = if runtime == "host" {
                let requirement_type =
                    wamn_connection_type::RequirementType::for_integration(&integration_type)
                        .ok_or_else(|| refuse("integration_version_unserved", &at))?;
                Some(ResolvedConnection {
                    requirement_type,
                    definition: connection.parameters.clone(),
                })
            } else {
                None
            };
            bindings.push(Binding {
                app: app.clone(),
                alias: name.to_string(),
                interface: declaration.interface,
                components: app_packages
                    .iter()
                    .flat_map(|p| {
                        p.components
                            .iter()
                            .filter(|(_, c)| c.connections.contains(&name))
                            .map(|(component, _)| {
                                crate::app_chart::plan::component_name(
                                    &p.package.id,
                                    &component.clone().into(),
                                )
                            })
                    })
                    .collect(),
                runtime_type: if runtime == "host" {
                    wamn_connection_type::RuntimeType::Host
                } else {
                    wamn_connection_type::RuntimeType::Wasm
                },
                target_type: row.placement.clone(),
                connection_id: connection.id.clone(),
                authority: connection.authority.clone(),
                integration_type,
                mode: declaration.mode,
                digest: *digest,
                resolved,
            });
        }
    }
    Ok(bindings)
}

#[cfg(test)]
mod tests {
    use super::plan::interface_compatible;

    #[tokio::test]
    #[ignore = "requires: docker, bin:helm"]
    async fn a_package_file_store_requires_an_environment_binding() -> anyhow::Result<()> {
        use super::{EnvDocument, LifecycleLock, PackageManifest, analyse};
        use crate::env::database::DatabaseConnection;
        use anyhow::Context as _;
        use std::path::Path;
        use wamn_test_infrastructure::{containers::start_postgres, identity};

        let source =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/apps/wamn_issue_tracker");
        let path = wamn_build_output::package_manifest_path(&source);
        let manifest = std::fs::read(&path).with_context(|| format!("read {}", path.display()))?;
        let package = PackageManifest::from_slice(&manifest)?;
        let mut document = EnvDocument::from_json(
            br#"{"org":"acme","project":"tracker","env":"dev","target":"cloud",
                 "revocation_seconds":0,"apps":{"wamn-issue-tracker":{}}}"#,
        )?;
        let app = document
            .apps
            .values_mut()
            .next()
            .expect("the selected application");
        app.current = Some(wamn_digest::bytes_sha256(&manifest));
        app.packages.insert(package.package.id.clone());
        let triple = document.triple();

        let postgres = start_postgres().await?;
        let system = identity::system(&postgres).await;
        let project = postgres.create_database("tracker").await?;
        let system = LifecycleLock::open(
            DatabaseConnection::Direct(system.as_str()),
            &triple.org,
            &triple.env,
        )
        .await?;
        let project = LifecycleLock::open(
            DatabaseConnection::Direct(project.as_str()),
            &triple.org,
            &triple.env,
        )
        .await?;
        let result = analyse(&system, &project, &document, [&package]).await;
        project.release().await;
        system.release().await;
        let refusal = result.expect_err("the files alias is unbound");
        assert_eq!(refusal.code, "connection_unbound");
        assert_eq!(refusal.context, "wamn-issue-tracker.files");
        Ok(())
    }

    #[test]
    fn a_read_requirement_refuses_a_write_interface() {
        use wamn_package::manifest::ConnectionMode::{Read, Write};
        let writes = vec!["wamn:modbus/write@1.0.0".to_owned()];
        assert!(!super::mode_satisfies(
            Read,
            "wamn:modbus/write@1.0.0",
            &writes
        ));
        assert!(super::mode_satisfies(
            Write,
            "wamn:modbus/write@1.0.0",
            &writes
        ));
        assert!(super::mode_satisfies(
            Read,
            "wamn:modbus/read@1.0.0",
            &writes
        ));
    }

    #[test]
    fn imports_require_the_exported_interface_and_a_compatible_version() {
        assert!(interface_compatible(
            "acme:meter/read@1.1.0",
            "acme:meter/read@1.2.0"
        ));
        assert!(interface_compatible(
            "acme:meter/read@0.2.1",
            "acme:meter/read@0.2.3"
        ));
        for export in [
            "acme:meter/write@1.1.0",
            "other:meter/read@1.1.0",
            "acme:meter/read@2.0.0",
            "acme:meter/read@1.0.0",
        ] {
            assert!(!interface_compatible("acme:meter/read@1.1.0", export));
        }
        assert!(!interface_compatible(
            "acme:meter/read@0.2.0",
            "acme:meter/read@0.3.0"
        ));
    }
}
