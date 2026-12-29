use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context as _, ensure};
use serde_json::{Map, Value, json};
use wamn_app::app_config::{
    AppComponent, AppConfig, AppConnection, AppOperation, AppOperationType, ReadModel,
};
use wamn_component_policy::{ComponentDescriptor, PackageManifest};
use wamn_oci_reference::{ComponentArtifactBase, ComponentArtifactReferenceError};
use wamn_package::canonical_name::CanonicalName;
use wamn_package::manifest::deploy::PublishedComponent;
use wamn_package::record_history::history_table_name;
use wamn_package::{ComponentConnectionType, OperationType, PackageName};
use wamn_package::{changes::ChangesTable, manifest::source_name::SourceName};
use wamn_registry::configuration::Client;
use wamn_registry::resource_names::INGRESS_COMPONENT;
use wamn_routes::http_route_data::RouteDefinition;

use super::binding::Binding;

const WORKFLOW_BINDING: &str = "workflow";
const NATS_VERSION: &str = "0.1.3";

const HTTP_SUFFIX: &str = "http";

/// The route WorkloadDaemonSet and its Service share the name `<release>-http`.
pub fn workload_name(release_name: &str) -> String {
    wamn_registry::name::resource_suffix(release_name, HTTP_SUFFIX)
}

/// Publication results used to configure an application workload.
#[derive(Debug)]
pub struct Publication<'a> {
    pub routes: Vec<RouteDefinition>,
    pub operations: BTreeMap<PackageName, BTreeMap<CanonicalName, PublishedOperation>>,
    pub schemas: BTreeMap<&'a PackageName, Option<String>>,
}

/// The dispatch type and input key recorded for a compiled operation.
#[derive(Debug)]
pub struct PublishedOperation {
    pub type_: OperationType,
    pub idempotency: Option<String>,
}

/// Every application has one route workload, including applications without HTTP routes.
/// Its configuration derives from the coordinate.
#[expect(
    clippy::too_many_arguments,
    reason = "the route workload derives from separate project, package, and binding inputs"
)]
pub fn roles(
    package_manifests: &BTreeMap<PackageName, PackageManifest>,
    publication: &Publication<'_>,
    org: &wamn_registry::OrgId,
    project: &wamn_registry::ProjectId,
    env: &wamn_registry::EnvName,
    app: &wamn_registry::AppName,
    grant_cache_seconds: u32,
    bindings: &[Binding],
    integration_repository: &str,
) -> anyhow::Result<Role> {
    let mut components = Vec::new();
    let mut connection_plan = ConnectionPlan::default();
    let bindings = bindings.iter().filter(|binding| &binding.app == app);
    // The host reaches Cloud Storage for a store without a component too.
    if bindings
        .clone()
        .any(|binding| binding.integration_type.as_str() == "gcs")
    {
        connection_plan.ports.insert(443);
    }
    let integration_repository =
        wamn_oci_reference::parse_component_artifact_base(integration_repository);
    let component_names: BTreeSet<_> = published_components(package_manifests)
        .map(|(package, component)| component_name(package, &component.descriptor.component))
        .chain(std::iter::once(INGRESS_COMPONENT.to_owned()))
        .collect();
    let mut connections = Vec::new();
    for binding in bindings
        .clone()
        .filter(|binding| binding.components.is_empty())
    {
        let alias: CanonicalName = binding.alias.parse()?;
        require_binding_name(binding, &component_names, &mut connection_plan.declared)?;
        connections.push(app_connection(
            binding,
            alias.clone(),
            alias.into(),
            binding.mode.into(),
        ));
    }
    let mut captured = BTreeMap::new();
    let mut screen_topics = BTreeMap::new();
    for (package, manifest) in package_manifests {
        for (name, operation) in &manifest.custom_operations {
            if operation.type_ == OperationType::ScreenTopic {
                let identity =
                    wamn_package::manifest::canonical_operation_identity(&manifest.package, name)?;
                screen_topics.insert(
                    identity.into(),
                    operation
                        .topics
                        .clone()
                        .context("screen topic requires topics")?,
                );
            }
        }
        for (name, model) in wamn_package::package_schema::captured_models(manifest) {
            let table = model.table.as_str();
            let history = model
                .log_retention()
                .map(|_| Cow::Owned(history_table_name(table)));
            for name_in_db in std::iter::once(Cow::Borrowed(table)).chain(history) {
                captured
                    .entry((model.schema.as_str(), name_in_db))
                    .and_modify(|owner| *owner = None)
                    .or_insert(Some((package, name)));
            }
        }
    }
    let mut typed_operations = BTreeSet::new();
    for (package_id, component) in published_components(package_manifests) {
        let name = component_name(package_id, &component.descriptor.component);
        let manifest = &package_manifests[package_id];
        let connections = component_connections(
            &component.descriptor,
            &name,
            bindings.clone(),
            &component_names,
            &integration_repository,
            &mut connection_plan,
        )?;
        let operations = component_operations(
            &component.descriptor,
            &name,
            manifest,
            publication.operations.get(package_id),
            &mut typed_operations,
            &ReadSources {
                captured: &captured,
                bases: base_tables(package_manifests, manifest, &component.descriptor),
            },
        )?;
        components.push(AppComponent {
            name,
            package: package_id.clone(),
            base_packages: base_packages(package_manifests, manifest)?,
            digest: component.descriptor.component_digest,
            connections,
            schema: publication
                .schemas
                .get(package_id)
                .with_context(|| format!("missing runtime schema result for {package_id}"))?
                .clone(),
            edge_connections: manifest.components[component.descriptor.component.as_str()]
                .edge_connections,
            written_join_order: manifest.components[component.descriptor.component.as_str()]
                .written_join_order,
            operations,
        });
    }
    let app = AppConfig {
        org: org.clone(),
        project: project.clone(),
        env: env.clone(),
        app: app.clone(),
        grant_cache_seconds,
        connections,
        screen_topics,
        components,
    };
    let mut config = Map::new();
    for (key, value) in [
        (
            "wamn.project_env_key",
            wamn_registry::project_env_key(org, project, env).to_string(),
        ),
        ("wamn.project", project.to_string()),
        ("wamn.env", env.to_string()),
    ] {
        config.insert(key.into(), value.into());
    }
    config.insert(
        wamn_routes::HTTP_ROUTES_CONFIG.into(),
        serde_json::to_string(&publication.routes)?.into(),
    );
    config.insert(
        wamn_app::app_config::APP_CONFIG.into(),
        serde_json::to_string(&app)?.into(),
    );
    let descriptors =
        published_components(package_manifests).map(|(_, component)| &component.descriptor);
    let mut host_interfaces =
        host_interfaces(descriptors, !connection_plan.integrations.is_empty())?;
    host_interfaces.push(nats_interfaces(org, project, env));
    Ok(Role {
        config,
        host_interfaces,
        integration_components: connection_plan.integrations.into_values().collect(),
        connection_ports: connection_plan.ports,
    })
}

/// The bases that a package pins, with the bases of those bases.
fn base_packages(
    package_manifests: &BTreeMap<PackageName, PackageManifest>,
    package: &PackageManifest,
) -> anyhow::Result<BTreeSet<PackageName>> {
    let mut bases = BTreeSet::new();
    let mut pending = vec![package];
    while let Some(manifest) = pending.pop() {
        for base in manifest.base_dependencies.values() {
            if bases.insert(base.package.clone()) {
                pending.push(
                    package_manifests
                        .get(&base.package)
                        .with_context(|| format!("missing base manifest {}", base.package))?,
                );
            }
        }
    }
    Ok(bases)
}

#[derive(Default)]
struct ConnectionPlan<'a> {
    declared: BTreeMap<&'a str, &'a str>,
    integrations: BTreeMap<&'a str, serde_json::Value>,
    ports: BTreeSet<u16>,
}

fn component_connections<'a>(
    component: &ComponentDescriptor,
    name: &str,
    bindings: impl Iterator<Item = &'a Binding>,
    component_names: &BTreeSet<String>,
    integration_repository: &Result<ComponentArtifactBase, ComponentArtifactReferenceError>,
    plan: &mut ConnectionPlan<'a>,
) -> anyhow::Result<Vec<AppConnection>> {
    let mut connections = Vec::new();
    for binding in bindings {
        let alias = binding.alias.parse()?;
        let host_connection_type = ComponentConnectionType::from_import(&binding.interface);
        let selector = component.connections.iter().find(|connection| {
            connection.store_alias.accepts(&alias)
                && host_connection_type == Some(connection.requirement_type)
                && match &connection.mode {
                    wamn_package::ConnectionMode::ByBinding(packages) => packages
                        .values()
                        .any(|aliases| aliases.contains_key(&alias)),
                    _ => true,
                }
        });
        let (selector, mode) = if binding.components.contains(name) {
            (alias.clone().into(), binding.mode.into())
        } else if let Some(connection) = selector {
            (connection.store_alias.clone(), connection.mode.clone())
        } else {
            continue;
        };
        require_binding_name(binding, component_names, &mut plan.declared)?;
        if binding.runtime_type == wamn_connection_type::RuntimeType::Wasm {
            let base = integration_repository.as_ref().map_err(Clone::clone)?;
            let digest = binding
                .digest
                .as_ref()
                .context("wasm integration has no digest")?;
            let authority = binding
                .authority
                .as_deref()
                .context("wasm connection has no fixed authority")?;
            let port = wamn_http::wasm_authority::wasm_authority_port(authority)
                .with_context(|| format!("wasm connection {}", binding.alias))?;
            plan.integrations.entry(&binding.alias).or_insert_with(|| {
                let image = format!("{}/{}@{digest}", base.registry(), base.repository());
                serde_json::json!({
                    "name": binding.alias,
                    "image": image,
                    "authority": authority,
                    "egressPort": port,
                    "connection": binding.connection_id,
                })
            });
        }
        if let Some(resolved) = binding.resolved.as_ref().filter(|resolved| {
            resolved.requirement_type == wamn_connection_type::RequirementType::Http
        }) {
            plan.ports.extend(
                http_connection_ports(&resolved.definition)
                    .with_context(|| format!("http connection {}", binding.alias))?
                    .into_iter()
                    .flatten(),
            );
        }
        connections.push(app_connection(binding, alias, selector, mode));
    }
    Ok(connections)
}

fn require_binding_name<'a>(
    binding: &'a Binding,
    component_names: &BTreeSet<String>,
    declared: &mut BTreeMap<&'a str, &'a str>,
) -> anyhow::Result<()> {
    ensure!(
        !component_names.contains(&binding.alias),
        "declared connection {} conflicts with a component name",
        binding.alias
    );
    if let Some(previous) = declared.insert(&binding.alias, &binding.connection_id) {
        ensure!(
            previous == binding.connection_id,
            "declared name {} is bound to two connections in one workload",
            binding.alias
        );
    }
    Ok(())
}

fn app_connection(
    binding: &Binding,
    name: CanonicalName,
    selector: wamn_package::ComponentConnectionAlias,
    mode: wamn_package::ConnectionMode,
) -> AppConnection {
    AppConnection {
        name,
        selector,
        connection_id: binding.connection_id.clone(),
        mode,
        interface: if ComponentConnectionType::from_import(&binding.interface)
            == Some(ComponentConnectionType::Blobstore)
        {
            ComponentConnectionType::Blobstore.import_package().into()
        } else {
            binding.interface.clone()
        },
        integration_type: binding.integration_type.clone(),
        runtime_type: binding.runtime_type,
        target_type: binding.target_type.clone(),
    }
}

type CapturedModels<'a> =
    BTreeMap<(&'a str, Cow<'a, str>), Option<(&'a PackageName, &'a SourceName)>>;

struct ReadSources<'a> {
    captured: &'a CapturedModels<'a>,
    bases: Option<Vec<&'a ChangesTable>>,
}

impl ReadSources<'_> {
    fn models(&self, operation: &wamn_package::OperationContract) -> Option<BTreeSet<ReadModel>> {
        let mut models = BTreeSet::new();
        for table in operation
            .read_tables
            .as_ref()?
            .iter()
            .chain(self.bases.as_ref()?.iter().copied())
        {
            if table.schema == "platform"
                || wamn_package::manifest::CONTROL_OWNED_RELATION_TABLES
                    .contains(&table.table.as_str())
            {
                continue;
            }
            let (package, model) = self
                .captured
                .get(&(table.schema.as_str(), Cow::Borrowed(table.table.as_str())))?
                .as_ref()
                .copied()?;
            models.insert(ReadModel {
                package: package.clone(),
                model: model.clone(),
            });
        }
        (!models.is_empty()).then_some(models)
    }
}

// Composition connects imports by export name. The descriptor records members,
// but cannot say which entry calls which export inside a member.
fn base_tables<'a>(
    packages: &'a BTreeMap<PackageName, PackageManifest>,
    package: &'a PackageManifest,
    component: &'a ComponentDescriptor,
) -> Option<Vec<&'a ChangesTable>> {
    let mut tables = Vec::new();
    let mut pending = vec![(package, component)];
    let mut seen = BTreeSet::new();
    while let Some((member, descriptor)) = pending.pop() {
        for digest in &descriptor.embedded_bases {
            if !seen.insert(digest) {
                continue;
            }
            let pin = member
                .base_dependencies
                .values()
                .find(|pin| &pin.digest == digest)?;
            let base = packages.get(&pin.package)?;
            let component = &base
                .deploy
                .as_ref()?
                .components
                .values()
                .find(|item| &item.descriptor.component_digest == digest)?
                .descriptor;
            for export in component.operations.keys() {
                let description = base
                    .compiled_operations
                    .values()
                    .find(|item| item.operation.operation.as_str() == export.as_str())?;
                tables.extend(description.operation.read_tables.as_ref()?);
            }
            pending.push((base, component));
        }
    }
    Some(tables)
}

fn component_operations<'a>(
    component: &'a ComponentDescriptor,
    name: &str,
    package: &PackageManifest,
    published_operations: Option<&BTreeMap<CanonicalName, PublishedOperation>>,
    typed_operations: &mut BTreeSet<&'a CanonicalName>,
    reads: &ReadSources<'_>,
) -> anyhow::Result<BTreeMap<CanonicalName, AppOperation>> {
    let compiled: BTreeMap<_, _> = package
        .compiled_operations
        .iter()
        .map(|(local, description)| {
            (
                description.operation.operation.as_str(),
                (local, description),
            )
        })
        .collect();
    let mut operations = BTreeMap::new();
    for (operation_name, operation) in &component.operations {
        let description = compiled.get(operation_name.as_str()).copied();
        let handler = if let Some((local, description)) = description
            && description.operation.type_ == OperationType::EventHandler
        {
            let declaration = package
                .custom_operations
                .get(local)
                .with_context(|| format!("missing handler declaration for {local}"))?;
            Some(wamn_app::app_config::AppHandler {
                package: package.package.id.clone(),
                operation: local.clone(),
                topics: declaration
                    .topics
                    .clone()
                    .context("missing handler topics")?,
                role: declaration.role.clone().context("missing handler role")?,
            })
        } else {
            None
        };
        let route = published_operations
            .and_then(|operations| operations.get(operation_name))
            .filter(|route| !route.type_.subscribes());
        let type_ = route.and_then(|route| AppOperationType::from_operation(route.type_));
        if type_.is_some() || handler.is_some() {
            ensure!(
                typed_operations.insert(operation_name),
                "operation {operation_name} is declared by two components"
            );
        }
        let public = operation.registered_operation.is_some();
        operations.insert(
            operation_name.clone(),
            AppOperation {
                handler,
                component: name.to_owned(),
                public,
                read_models: if public && type_ == Some(AppOperationType::Read) {
                    description.and_then(|(_, item)| reads.models(&item.operation))
                } else {
                    None
                },
                host_transaction: operation.host_transaction,
                type_,
                idempotency_key: route.filter(|route| !route.type_.is_read()).map(|route| {
                    route
                        .idempotency
                        .clone()
                        .unwrap_or_else(|| "request_id".to_owned())
                }),
                envelope_maximum: description.and_then(|(_, description)| {
                    Some(description.input.envelope.as_ref()?.limit.maximum)
                }),
                signed_result: wamn_component_policy::signed_file_reads(operation)?,
            },
        );
    }
    Ok(operations)
}

fn nats_interfaces(
    org: &wamn_registry::OrgId,
    project: &wamn_registry::ProjectId,
    env: &wamn_registry::EnvName,
) -> serde_json::Value {
    serde_json::json!({
        "namespace": "wasmcloud",
        "package": "nats",
        "version": NATS_VERSION,
        "name": WORKFLOW_BINDING,
        "interfaces": ["jetstream"],
        "config": {
            "stream-allow": wamn_registry::name::workflow_streams(org, project, env),
            "subject-allow": wamn_registry::name::workflow_subjects(org, project, env),
        },
    })
}

/// The TCP ports of one host HTTP connection: its primary authority and its
/// OAuth `token_authority` when present, each with the scheme's default port.
fn http_connection_ports(definition: &serde_json::Value) -> anyhow::Result<[Option<u16>; 2]> {
    use wamn_authority::connection_authority::{
        TlsPolicy, parse_http_connection_authority, parse_http_definition,
    };
    let primary = parse_http_definition(definition)?.authority().port();
    let token = definition
        .pointer("/auth/token_authority")
        .and_then(serde_json::Value::as_str)
        .map(|authority| {
            parse_http_connection_authority(
                &format!("https://{authority}/"),
                TlsPolicy::VerifyAuthority,
            )
        })
        .transpose()?
        .map(|authority| authority.authority().port());
    Ok([Some(primary), token])
}

/// Unnamed host interfaces, including logging for components that only print.
pub fn host_interfaces<'a>(
    components: impl IntoIterator<Item = &'a ComponentDescriptor>,
    has_integrations: bool,
) -> anyhow::Result<Vec<serde_json::Value>> {
    // A host entry opts the workload into the logger's WASI stream overrides.
    let log = wamn_component_policy::PLATFORM_IMPORT_REGISTRY
        .iter()
        .find(|row| row.package == "wamn:log")
        .context("wamn:log missing from platform imports")?;
    let mut packages =
        BTreeMap::from([(("wamn", "log"), (log.version, BTreeSet::from(["logging"])))]);
    for component in components {
        for import in &component.imports {
            let Some((package, rest)) = import.split_once('/') else {
                continue;
            };
            let ambient_or_sql = matches!(
                package,
                "wamn:postgres" | "wamn:topic" | "wamn:log" | "wasi:logging"
            );
            if !ambient_or_sql && !ComponentConnectionType::is_import_package(package) {
                continue;
            }
            let (namespace, package) = package.split_once(':').context("host import namespace")?;
            let (interface, version) = rest.rsplit_once('@').context("host import version")?;
            let entry = packages
                .entry((namespace, package))
                .or_insert((version, std::collections::BTreeSet::new()));
            ensure!(
                entry.0 == version,
                "two versions of host interface package {namespace}:{package}"
            );
            if ambient_or_sql || ComponentConnectionType::from_import(import).is_some() {
                entry.1.insert(interface);
            }
        }
    }
    let mut interfaces: Vec<_> = packages
        .into_iter()
        .filter(|(_, (_, interfaces))| !interfaces.is_empty())
        .map(|((namespace, package), (version, interfaces))| {
            serde_json::json!({
                "namespace": namespace,
                "package": package,
                "version": version,
                "interfaces": interfaces,
            })
        })
        .collect();
    if has_integrations {
        interfaces.push(serde_json::json!({"namespace":"wamn","package":"integration","version":"0.1.0","interfaces":["bound"]}));
    }
    Ok(interfaces)
}

/// Iterate the published components in the selected packages and their dependencies.
pub fn published_components(
    packages: &BTreeMap<PackageName, PackageManifest>,
) -> impl Iterator<
    Item = (
        &PackageName,
        &PublishedComponent<wamn_component_policy::ComponentDescriptor>,
    ),
> {
    packages.iter().flat_map(|(package, manifest)| {
        manifest
            .deploy
            .iter()
            .flat_map(|deploy| deploy.components.values())
            .map(move |component| (package, component))
    })
}

/// The sibling name used by both chart components and operation dispatch facts.
pub fn component_name(package: &PackageName, component: &CanonicalName) -> String {
    format!("{package}-{component}")
}

/// Render the install values of one application.
pub fn values(input: &ValuesInput<'_>) -> anyhow::Result<Value> {
    ensure!(
        input.apps.len() == 1,
        "a release must select exactly one application"
    );

    let env = wamn_registry::name::host_status(&input.org, &input.project, &input.env);
    let mut values = Map::new();
    values.insert(
        "release".into(),
        json!({"manifestDigest": input.manifest_digest.to_string()}),
    );
    values.insert("env".into(), env.into());
    if let Some(client) = input.client {
        values.insert("client".into(), serde_json::to_value(client)?);
    }
    values.insert("namespace".into(), input.namespace.into());
    values.insert("project".into(), input.project.to_string().into());
    values.insert(
        "apps".into(),
        serde_json::to_value(&input.apps).context("render the applications")?,
    );
    values.insert(
        "route".into(),
        Value::Object(Map::from_iter([
            ("name".into(), INGRESS_COMPONENT.into()),
            ("config".into(), Value::Object(input.route.config.clone())),
        ])),
    );
    values.insert(
        "components".into(),
        serde_json::to_value(&input.route.integration_components)?,
    );
    values.insert(
        "connectionPorts".into(),
        serde_json::to_value(&input.route.connection_ports)?,
    );
    values.insert(
        "hostInterfaces".into(),
        serde_json::to_value(&input.route.host_interfaces)?,
    );
    values.insert(
        "hostGroup".into(),
        wamn_registry::name::env_host_name(&input.org, &input.env).into(),
    );
    values.insert(
        "projectHostLabel".into(),
        wamn_registry::name::project_host_label(&input.project).into(),
    );
    values.insert(
        "projectHostLabelValue".into(),
        wamn_registry::name::PROJECT_HOST_LABEL_VALUE.into(),
    );
    Ok(Value::Object(values))
}

/// The application's route workload and its configuration.
#[derive(Debug, Clone)]
pub struct Role {
    /// `localResources.config` of the ingress component.
    pub config: Map<String, Value>,
    pub host_interfaces: Vec<serde_json::Value>,
    pub integration_components: Vec<serde_json::Value>,
    /// The ports of the bound host HTTP connections, opened to public IPv4.
    pub connection_ports: BTreeSet<u16>,
}

/// The inputs of one application's install values.
#[derive(Debug, Clone)]
pub struct ValuesInput<'a> {
    pub namespace: &'a str,
    pub org: wamn_registry::OrgId,
    pub project: wamn_registry::ProjectId,
    pub env: wamn_registry::EnvName,
    /// `sha256:<hex>` of the release manifest.
    pub manifest_digest: wamn_digest::Digest,
    pub client: Option<&'a Client>,
    /// Exactly one application's membership, retained in Helm values for status reads.
    pub apps: wamn_registry::EnvApps,
    pub route: Role,
}

#[cfg(test)]
mod tests {
    use super::{
        BTreeMap, OperationType, PackageManifest, PackageName, Publication, PublishedOperation,
        roles,
    };
    use crate::app_chart::{binding::Binding, resolved_connection::ResolvedConnection};

    const OPERATION: &str = "source-fixture:item/get@1.0.0";

    /// One admitted component that exports `operations` and imports `imports`.
    fn component(name: &str, operations: &[&str], imports: &[&str]) -> serde_json::Value {
        let digest = wamn_digest::bytes_sha256(name.as_bytes());
        serde_json::json!({
            "descriptor": {
                "component": name,
                "interface-version": "1.0.0",
                "component-digest": digest,
                "operations": operations.iter().map(|operation| ((*operation).to_owned(), serde_json::json!({
                    "input-ports": [], "output-ports": [], "parameters": []
                }))).collect::<serde_json::Map<_, _>>(),
                "imports": imports,
                "imports-fingerprint": digest,
                "effects": [],
                "connections": [],
            },
            "image_digest": digest,
        })
    }

    /// The fixture package with the supplied components.
    fn packages(components: &[serde_json::Value]) -> BTreeMap<PackageName, PackageManifest> {
        let name = |component: &serde_json::Value| {
            component["descriptor"]["component"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let declarations: serde_json::Map<String, serde_json::Value> = components
            .iter()
            .map(|component| (name(component), serde_json::json!({})))
            .collect();
        let deployed: serde_json::Map<String, serde_json::Value> = components
            .iter()
            .map(|component| (name(component), component.clone()))
            .collect();
        let manifest: PackageManifest = serde_json::from_value(serde_json::json!({
            "package": {"id": "source_fixture", "version": "1.0.0"},
            "models": {},
            "connections": {},
            "components": declarations,
            "deploy": {"routes": {}, "components": deployed},
        }))
        .unwrap();
        BTreeMap::from([(manifest.package.id.clone(), manifest)])
    }

    /// A host HTTP connection bound by `alias` to component `component`.
    fn binding(alias: &str, connection_id: &str, component: &str) -> Binding {
        Binding {
            app: "app".parse().unwrap(),
            alias: alias.to_owned(),
            interface: "wamn:connection/http@0.1.0".to_owned(),
            components: [component.to_owned()].into(),
            runtime_type: wamn_connection_type::RuntimeType::Host,
            target_type: "cloud".to_owned(),
            connection_id: connection_id.to_owned(),
            authority: None,
            integration_type: "http".parse().unwrap(),
            mode: wamn_package::manifest::ConnectionMode::Write,
            digest: None,
            resolved: None,
        }
    }

    fn render(
        packages: &BTreeMap<PackageName, PackageManifest>,
        bindings: &[Binding],
    ) -> anyhow::Result<super::Role> {
        let (package, _) = packages.first_key_value().unwrap();
        let publication = Publication {
            routes: Vec::new(),
            operations: BTreeMap::from([(
                package.clone(),
                BTreeMap::from([(
                    OPERATION.parse().unwrap(),
                    PublishedOperation {
                        type_: OperationType::Get,
                        idempotency: None,
                    },
                )]),
            )]),
            schemas: packages.keys().map(|id| (id, None)).collect(),
        };
        roles(
            packages,
            &publication,
            &"acme".parse().unwrap(),
            &"shop".parse().unwrap(),
            &"dev".parse().unwrap(),
            &"app".parse().unwrap(),
            60,
            bindings,
            "registry.example/integrations",
        )
    }

    /// The sibling name of `component` in the one fixture package.
    fn sibling(packages: &BTreeMap<PackageName, PackageManifest>, component: &str) -> String {
        let (package, _) = packages.first_key_value().unwrap();
        super::component_name(package, &component.parse().unwrap())
    }

    #[test]
    fn read_models_follow_composed_bases_and_require_capture() {
        use serde_json::{Value, json};
        let mut root = component("items", &[OPERATION], &[]);
        root["descriptor"]["operations"][OPERATION]["registered-operation"] = json!(OPERATION);
        let mut packages = packages(&[root]);
        let read = |export: &str, tables: &[&str]| {
            json!({"item.get": {"operation": {
                "operation": export, "type": "get", "visibility": "public",
                "read_tables": tables.iter().map(|table| json!({"schema":"shop","table":table})).collect::<Vec<_>>()
            }}})
        };
        let config = |packages: &BTreeMap<PackageName, PackageManifest>| {
            let role = render(packages, &[]).unwrap();
            let app: Value = serde_json::from_str(
                role.config[wamn_app::app_config::APP_CONFIG]
                    .as_str()
                    .unwrap(),
            )
            .unwrap();
            app["components"][0]["operations"][OPERATION].clone()
        };
        let root = packages.get_mut("source_fixture").unwrap();
        root.compiled_operations = serde_json::from_value(read(OPERATION, &[])).unwrap();
        let empty = config(&packages);
        assert!(empty.get("read-models").is_none());
        serde_json::from_value::<super::AppOperation>(empty).unwrap();

        for (parent, id, table) in [
            ("source_fixture", "store_base", "items"),
            ("store_base", "store_core", "prices"),
        ] {
            let package: PackageName = id.parse().unwrap();
            let export = format!("{}:item/get@1.0.0", package.wit_name());
            let member = component(id, &[&export], &[]);
            let digest = wamn_digest::bytes_sha256(id.as_bytes());
            let parent = packages.get_mut(parent).unwrap();
            parent.base_dependencies = serde_json::from_value(json!({"base":{
                "package":id, "version":"1.0.0", "digest":digest, "operations":["item.get"]
            }}))
            .unwrap();
            parent
                .deploy
                .as_mut()
                .unwrap()
                .components
                .values_mut()
                .next()
                .unwrap()
                .descriptor
                .embedded_bases
                .insert(digest);
            let base = serde_json::from_value(json!({
                "package":{"id":id,"version":"1.0.0"}, "connections":{},
                "models":{"item":{"schema":"shop","table":table,"owner":id,
                    "audit_log":{"columns":[],"retention":"P30D"},
                    "default_sort":{"field":"id","direction":"ascending"},"operations":{}}},
                "components":{(id):{}}, "deploy":{"routes":{},"components":{(id):member}},
                "compiled_operations":read(&export, &[table])
            }))
            .unwrap();
            packages.insert(package, base);
        }
        let expected = json!([
            {"package":"store_base","model":"item"},
            {"package":"store_core","model":"item"}
        ]);
        let check_capture = |packages: &mut BTreeMap<PackageName, PackageManifest>| {
            for cdc in [None, Some(wamn_package::manifest::CdcDisposition::Excluded)] {
                packages
                    .get_mut("store_core")
                    .unwrap()
                    .models
                    .get_mut("item")
                    .unwrap()
                    .cdc = cdc;
                let operation = config(packages);
                assert_eq!(
                    operation.get("read-models"),
                    cdc.is_none().then_some(&expected)
                );
            }
        };
        check_capture(&mut packages);

        // The overlay reads one base's history. The other read comes through composition.
        packages
            .get_mut("source_fixture")
            .unwrap()
            .compiled_operations =
            serde_json::from_value(read(OPERATION, &["items_history"])).unwrap();
        for (package, tables) in [
            ("store_base", &[][..]),
            ("store_core", &["prices_history"][..]),
        ] {
            let base = packages.get_mut(package).unwrap();
            let export = base.compiled_operations["item.get"]
                .operation
                .operation
                .as_str();
            base.compiled_operations = serde_json::from_value(read(export, tables)).unwrap();
        }
        check_capture(&mut packages);
    }

    #[test]
    fn screen_topic_reaches_the_application_without_a_component() {
        use serde_json::json;
        let mut packages = packages(&[]);
        packages.values_mut().next().unwrap().custom_operations = serde_json::from_value(json!({
            "reading.live":{"type":"screen_topic","visibility":"public","permission":"reading.live",
            "input":{"fields":[]},"topics":["device.reading.*"]}
        }))
        .unwrap();
        let role = render(&packages, &[]).unwrap();
        let config: serde_json::Value = serde_json::from_str(
            role.config[wamn_app::app_config::APP_CONFIG]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            config["screen-topics"]["source-fixture:reading/live@1.0.0"],
            json!(["device.reading.*"])
        );
    }

    #[test]
    fn handler_subscription_reaches_the_application() {
        use serde_json::json;
        const EXPORT: &str = "source-fixture:item/changed@1.0.0";
        let mut packages = packages(&[component("events", &[EXPORT], &[])]);
        let package = packages.values_mut().next().unwrap();
        package.custom_operations = serde_json::from_value(json!({"item.changed":{
            "type":"event_handler", "visibility":"private", "input":{"fields":[]},
            "topics":["source_fixture.wamn.cdc.item.*"], "role":"reader"
        }}))
        .unwrap();
        package.compiled_operations = serde_json::from_value(json!({"item.changed":{"operation":{
            "operation":EXPORT, "type":"event_handler", "visibility":"private"
        }}}))
        .unwrap();
        let role = render(&packages, &[]).unwrap();
        let config: wamn_app::app_config::AppConfig = serde_json::from_str(
            role.config[wamn_app::app_config::APP_CONFIG]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        let operation = &config.components[0].operations[&EXPORT
            .parse::<wamn_package::canonical_name::CanonicalName>()
            .unwrap()];
        let handler = operation.handler.as_ref().unwrap();
        assert_eq!(handler.package, config.components[0].package);
        assert_eq!(handler.operation.as_str(), "item.changed");
        assert_eq!(handler.role.as_str(), "reader");
        assert_eq!(
            handler.topics[0].to_string(),
            "source_fixture.wamn.cdc.item.*"
        );
    }

    #[test]
    fn an_overlay_names_its_bases_and_a_plain_package_writes_no_key() {
        use serde_json::json;
        let mut packages = packages(&[component("a", &[], &[])]);
        let components = |packages: &_| {
            let role = render(packages, &[]).unwrap();
            let config: serde_json::Value = serde_json::from_str(
                role.config[wamn_app::app_config::APP_CONFIG]
                    .as_str()
                    .unwrap(),
            )
            .unwrap();
            config["components"].clone()
        };
        assert!(components(&packages)[0].get("base-packages").is_none());

        let pin = |base: &str| {
            json!({"base": {
                "package": base, "version": "1.0.0",
                "digest": wamn_digest::bytes_sha256(base.as_bytes()), "operations": [],
            }})
        };
        packages.values_mut().next().unwrap().base_dependencies =
            serde_json::from_value(pin("store_base")).unwrap();
        for (id, bases) in [
            ("store_base", pin("store_core")),
            ("store_core", json!({})),
            ("unrelated", json!({})),
        ] {
            let manifest: PackageManifest = serde_json::from_value(json!({
                "package": {"id": id, "version": "1.0.0"}, "models": {}, "connections": {},
                "components": {}, "base_dependencies": bases,
            }))
            .unwrap();
            packages.insert(manifest.package.id.clone(), manifest);
        }
        let component: wamn_app::app_config::AppComponent =
            serde_json::from_value(components(&packages)[0].clone()).unwrap();
        for (package, allowed) in [
            ("source_fixture", true),
            ("store_base", true),
            ("store_core", true),
            ("unrelated", false),
        ] {
            assert_eq!(
                component.can_publish_as(&package.parse().unwrap()),
                allowed,
                "{package}"
            );
        }
    }

    #[test]
    fn only_the_declaring_sibling_can_use_edge_connections() {
        let mut packages = packages(&[
            component("printer", &[], &["wamn:connection/http@0.1.0"]),
            component("other", &[], &[]),
        ]);
        packages
            .values_mut()
            .next()
            .unwrap()
            .components
            .get_mut("printer")
            .unwrap()
            .edge_connections = true;
        let role = render(&packages, &[]).unwrap();
        let config: wamn_app::app_config::AppConfig = serde_json::from_str(
            role.config[wamn_app::app_config::APP_CONFIG]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        let printer = sibling(&packages, "printer");
        for component in config.components {
            assert_eq!(component.edge_connections, component.name == printer);
            assert!(component.connections.is_empty());
        }
    }

    #[test]
    fn written_join_order_reaches_only_the_component_that_declares_it() {
        let mut packages =
            packages(&[component("fixed", &[], &[]), component("default", &[], &[])]);
        let manifest = packages.values_mut().next().unwrap();
        assert!(
            manifest
                .components
                .values()
                .all(|declaration| !declaration.written_join_order),
            "components that omit written_join_order must default to false"
        );
        manifest
            .components
            .get_mut("fixed")
            .unwrap()
            .written_join_order = true;
        let mut expected: Vec<_> = manifest
            .components
            .iter()
            .map(|(name, declaration)| {
                let sibling =
                    super::component_name(&manifest.package.id, &name.as_str().parse().unwrap());
                (sibling, declaration.written_join_order)
            })
            .collect();
        expected.sort_unstable();
        *manifest = serde_json::from_value(serde_json::to_value(&*manifest).unwrap()).unwrap();

        let role = render(&packages, &[]).unwrap();
        let config: wamn_app::app_config::AppConfig = serde_json::from_str(
            role.config[wamn_app::app_config::APP_CONFIG]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        let mut actual: Vec<_> = config
            .components
            .into_iter()
            .map(|entry| (entry.name, entry.written_join_order))
            .collect();
        actual.sort_unstable();
        assert_eq!(actual, expected);
    }

    #[test]
    fn package_connections_are_projected_without_component_access() {
        let packages = packages(&[component("a", &[], &[])]);
        let mut store = binding("files", "c1", "a");
        store.components.clear();
        store.interface = super::ComponentConnectionType::Blobstore
            .interfaces()
            .next()
            .expect("blobstore interface")
            .into();
        store.integration_type = "gcs".parse().unwrap();
        let mut server = binding("server", "c2", "a");
        server.components.clear();
        let bindings = [store, server];
        let role = render(&packages, &bindings).unwrap();
        let config: wamn_app::app_config::AppConfig = serde_json::from_str(
            role.config[wamn_app::app_config::APP_CONFIG]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(config.connections.len(), bindings.len());
        for binding in &bindings {
            let connection = config
                .connections
                .iter()
                .find(|connection| connection.name.as_str() == binding.alias)
                .expect("the package connection is in the release");
            assert_eq!(connection.connection_id, binding.connection_id);
            assert_eq!(connection.mode, binding.mode.into());
        }
        assert!(
            config
                .components
                .iter()
                .all(|component| component.connections.is_empty())
        );
    }

    #[test]
    fn a_connection_name_equal_to_a_component_name_is_refused() {
        let packages = packages(&[component("a", &[], &[])]);
        let a = sibling(&packages, "a");
        render(&packages, &[binding("store", "c1", &a)]).unwrap();
        for name in [a.as_str(), super::INGRESS_COMPONENT] {
            assert!(
                render(&packages, &[binding(name, "c1", &a)]).is_err(),
                "{name}"
            );
        }
    }

    #[test]
    fn a_name_bound_to_two_connections_is_refused() {
        let packages = packages(&[component("a", &[], &[]), component("b", &[], &[])]);
        let (a, b) = (sibling(&packages, "a"), sibling(&packages, "b"));
        render(
            &packages,
            &[binding("store", "c1", &a), binding("store", "c1", &b)],
        )
        .unwrap();
        assert!(
            render(
                &packages,
                &[binding("store", "c1", &a), binding("store", "c2", &b)]
            )
            .is_err()
        );
    }

    #[test]
    fn a_typed_operation_exported_by_two_components_is_refused() {
        // Palette exports have no operation contract and are exempt.
        render(
            &packages(&[
                component("a", &[OPERATION], &[]),
                component("b", &["palette"], &[]),
                component("c", &["palette"], &[]),
            ]),
            &[],
        )
        .unwrap();
        let duplicate = packages(&[
            component("a", &[OPERATION], &[]),
            component("b", &[OPERATION], &[]),
        ]);
        assert!(render(&duplicate, &[]).is_err());
    }

    #[test]
    fn only_gcs_adds_a_storage_port() {
        let packages = packages(&[component("a", &[], &[])]);
        let mut store = binding("files", "c1", "a");
        store.components.clear();
        store.interface = super::ComponentConnectionType::Blobstore
            .interfaces()
            .next()
            .unwrap()
            .into();
        for (provider, ports) in [("gcs", vec![443]), ("s3", vec![])] {
            store.integration_type = provider.parse().unwrap();
            let route = render(&packages, std::slice::from_ref(&store)).unwrap();
            assert_eq!(route.connection_ports, ports.into_iter().collect());
        }
    }

    #[test]
    fn the_connection_ports_are_the_bound_http_authority_ports() {
        let packages = packages(&[component("a", &[], &[])]);
        let a = sibling(&packages, "a");
        let definitions = [
            serde_json::json!({
                "primary-authority": "https://api.example.com/v1",
                "tls-verification": "verify-authority",
                "auth": {"token_authority": "auth.example.com:8443"},
            }),
            serde_json::json!({
                "primary-authority": "http://plain.example.com:8080/",
                "tls-verification": "disabled",
            }),
            serde_json::json!({
                "primary-authority": "https://other.example.com/",
                "tls-verification": "verify-authority",
            }),
        ];
        let expected: std::collections::BTreeSet<u16> = definitions
            .iter()
            .flat_map(|definition| {
                let primary = definition["primary-authority"].as_str().unwrap();
                let token = definition
                    .pointer("/auth/token_authority")
                    .map(|authority| format!("https://{}/", authority.as_str().unwrap()));
                std::iter::once(primary.to_owned()).chain(token)
            })
            .map(|url| {
                url::Url::parse(&url)
                    .unwrap()
                    .port_or_known_default()
                    .unwrap()
            })
            .collect();
        let bindings: Vec<_> = definitions
            .into_iter()
            .enumerate()
            .map(|(index, definition)| Binding {
                resolved: Some(ResolvedConnection {
                    requirement_type: wamn_connection_type::RequirementType::Http,
                    definition,
                }),
                ..binding(&format!("api{index}"), &format!("c{index}"), &a)
            })
            .collect();
        let route = render(&packages, &bindings).unwrap();
        assert_eq!(route.connection_ports, expected);
    }

    #[test]
    fn printed_output_has_a_logger_without_a_log_import() {
        let route = render(&packages(&[component("printer", &[], &[])]), &[]).unwrap();
        assert!(route.host_interfaces.iter().any(|entry| {
            entry["namespace"] == "wamn"
                && entry["package"] == "log"
                && entry["interfaces"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|name| name == "logging")
        }));
    }

    #[test]
    fn two_versions_of_one_host_interface_package_are_refused() {
        let statements = "wamn:postgres/statements@0.1.0";
        let (current, next) = ("wamn:postgres/client@0.1.0", "wamn:postgres/client@0.2.0");
        render(
            &packages(&[
                component("a", &[], &[statements]),
                component("b", &[], &[current]),
            ]),
            &[],
        )
        .unwrap();
        let mixed = packages(&[
            component("a", &[], &[statements]),
            component("b", &[], &[next]),
        ]);
        assert!(render(&mixed, &[]).is_err());
    }
}
