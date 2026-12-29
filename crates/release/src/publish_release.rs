//! Prepare route and workload facts for deployment.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use anyhow::{Context as _, ensure};

use wamn_component_policy::AdmittedComponentOperation;
use wamn_package::{OperationType, PackageCoordinate, ServingAttachment};
use wamn_routes::exposure::{
    HttpRoute as AuthoredHttpRoute, canonical_http_route_template, normalize_http_route,
};
use wamn_routes::http_route_data::route_definition;

mod attachments;
mod package_sources;

pub use attachments::merge_package_attachment_documents;
pub(crate) use attachments::plan::resolve_owned_route_methods;
pub use package_sources::route_contracts;

pub const ROUTE_CONTRACT_REFUSAL: &str = "route-contract-refused";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublishManifestErrorType {
    PackageManifest,
    UnauthenticatedRegisteredOperation,
    UnauthenticatedWrite,
    Document,
    DuplicateAttachmentId,
}

impl PublishManifestErrorType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PackageManifest => "package-manifest",
            Self::UnauthenticatedRegisteredOperation => "unauthenticated-registered-operation",
            Self::UnauthenticatedWrite => "unauthenticated-write",
            Self::Document => "document",
            Self::DuplicateAttachmentId => "duplicate-attachment-id",
        }
    }
}

#[derive(Debug)]
pub struct PublishManifestError {
    type_: PublishManifestErrorType,
    detail: String,
    source: Option<Box<dyn std::error::Error + Send + Sync>>,
}

impl PublishManifestError {
    pub fn new(type_: PublishManifestErrorType, detail: impl Into<String>) -> Self {
        Self {
            type_,
            detail: detail.into(),
            source: None,
        }
    }

    pub fn with_source(
        type_: PublishManifestErrorType,
        detail: impl Into<String>,
        source: impl std::error::Error + Send + Sync + 'static,
    ) -> Self {
        Self {
            type_,
            detail: detail.into(),
            source: Some(Box::new(source)),
        }
    }

    pub fn detail(&self) -> &str {
        &self.detail
    }
}

impl std::fmt::Display for PublishManifestError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{ROUTE_CONTRACT_REFUSAL} ({}): {}",
            self.type_.as_str(),
            self.detail
        )
    }
}

impl std::error::Error for PublishManifestError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_deref().map(|source| source as _)
    }
}

/// The facts a route takes from the generated contract of the operation it
/// calls, keyed by package id and exact operation.
pub type RouteContracts = BTreeMap<
    (
        wamn_package::PackageName,
        wamn_package::canonical_name::CanonicalName,
    ),
    RouteContract,
>;

/// Operation facts used to build a route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteContract {
    pub type_: OperationType,
    pub supports_changes: bool,
    reads: BTreeSet<(String, String)>,
    revision: Option<String>,
    pub idempotency: Option<String>,
}

impl RouteContract {
    /// Schema and relation names read by this operation.
    pub fn reads(&self) -> &BTreeSet<(String, String)> {
        &self.reads
    }

    /// Revision field returned by a single-record read.
    pub fn revision(&self) -> Option<&str> {
        self.revision.as_deref()
    }
}

/// Build ingress routes from deployed packages and their admitted exports.
pub fn deployment_routes(
    packages: &BTreeMap<wamn_package::PackageName, wamn_component_policy::PackageManifest>,
    contracts: &RouteContracts,
    app: &wamn_registry::AppName,
    digest: &wamn_digest::Digest,
    operation_deadline_ms: u64,
) -> anyhow::Result<Vec<wamn_routes::http_route_data::RouteDefinition>> {
    let documents = packages
        .values()
        .map(|package| {
            let deploy = package.deploy.as_ref().with_context(|| {
                format!(
                    "package {} has no compiled deploy section",
                    package.package.id
                )
            })?;
            Ok((
                PathBuf::from(package.package.id.as_str()),
                deploy.routes.clone(),
            ))
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    let attachments = merge_package_attachment_documents(documents)?;
    let attachments = resolve_owned_route_methods(attachments, contracts)?;
    let workflow_prefix = wamn_routes::workflow_http_prefix(app);
    let mut routes = Vec::with_capacity(attachments.len());
    for (id, attachment) in attachments {
        ensure!(
            !attachment.definition["route"]["path"]
                .as_str()
                .is_some_and(|path| {
                    path.strip_prefix(&workflow_prefix)
                        .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with('/'))
                }),
            "attachment {id} uses the application's workflow path {workflow_prefix}"
        );
        let component = &attachment.component;
        let operation = &attachment.operation;
        let export = packages
            .get(&attachment.package_id)
            .and_then(|package| package.deploy.as_ref())
            .and_then(|deploy| deploy.components.get(component))
            .and_then(|component| component.descriptor.operations.get(operation))
            .with_context(|| {
                format!("attachment {id} names an operation that no admitted component exports")
            })?;
        let contract = contracts
            .get(&(attachment.package_id.clone(), operation.clone()))
            .with_context(|| format!("attachment {id} names no compiled operation contract"))?;
        let signs_files =
            wamn_component_policy::signed_file_reads(export).map(|reads| reads.is_some());
        let (policy, route) = route_definition(
            &id,
            &attachment.definition,
            &attachment.auth_policy,
            operation,
            contract.type_,
            contract.supports_changes,
            contract
                .reads()
                .iter()
                .map(|(schema, relation)| (schema.as_str(), relation.as_str())),
            contract.revision(),
            contract.idempotency.as_deref(),
            matches!(signs_files, Ok(true)),
            digest,
            operation_deadline_ms,
        )
        .with_context(|| format!("attachment {id} has an invalid auth policy"))?;
        if policy.has_no_caller() {
            refuse_anonymous_reach(&id, export, operation.as_str())?;
        }
        signs_files.with_context(|| format!("attachment {id} has invalid signed file results"))?;
        ensure!(
            !contract.type_.subscribes(),
            "attachment {id} names an event subscription"
        );
        routes.push(
            route.with_context(|| format!("attachment {id} has an invalid route definition"))?,
        );
    }
    Ok(routes)
}

/// Refuse an anonymous attachment that reaches a registered operation or an
/// operation that begins a host transaction.
fn refuse_anonymous_reach(
    attachment_id: &wamn_package::canonical_name::CanonicalName,
    operation: &AdmittedComponentOperation,
    site: &str,
) -> Result<(), PublishManifestError> {
    if let Some(operation) = operation.registered_operation.as_ref() {
        return Err(PublishManifestError::new(
            PublishManifestErrorType::UnauthenticatedRegisteredOperation,
            format!(
                "attachment {attachment_id:?} reaches registered operation \
                 {operation:?} at {site}; set auth-policy modes = \
                 [{mode:?}]",
                mode = wamn_package::PAT_AUTHENTICATION_MODE,
            ),
        ));
    }
    if operation.host_transaction {
        return Err(PublishManifestError::new(
            PublishManifestErrorType::UnauthenticatedWrite,
            format!(
                "attachment {attachment_id:?} reaches an operation that begins a host \
                 transaction at {site}; set auth-policy modes = [{mode:?}]",
                mode = wamn_package::PAT_AUTHENTICATION_MODE,
            ),
        ));
    }
    Ok(())
}

/// Parse one exact `PACKAGE_ID@PACKAGE_VERSION` package coordinate.
pub fn parse_package(value: &str) -> Result<PackageCoordinate, String> {
    let (package_id, package_version) = value
        .rsplit_once('@')
        .ok_or_else(|| "expected PACKAGE_ID@PACKAGE_VERSION".to_owned())?;
    Ok(PackageCoordinate::new(
        package_id
            .parse()
            .map_err(|error: wamn_package::ParsePackageNameError| error.to_string())?,
        package_version
            .parse::<wamn_package::package_version::PackageVersion>()
            .map_err(|error| error.to_string())?,
    ))
}

/// The schemas that the SQL declarations of one package name.
fn declared_schemas(manifest: &wamn_component_policy::PackageManifest) -> BTreeSet<&str> {
    let models = manifest.models.values().map(|model| &model.schema);
    let internal = manifest
        .internal_relations
        .values()
        .map(|relation| &relation.schema);
    let operations = manifest
        .custom_operations
        .values()
        .flat_map(|operation| &operation.relations)
        .map(|relation| &relation.schema);
    models
        .chain(internal)
        .chain(operations)
        .map(wamn_package::manifest::source_name::SourceName::as_str)
        .collect()
}

/// The admitted descriptors of the published components of one package.
fn published_descriptors(
    manifest: &wamn_component_policy::PackageManifest,
) -> impl Iterator<Item = &wamn_component_policy::ComponentDescriptor> {
    manifest
        .deploy
        .iter()
        .flat_map(|deploy| deploy.components.values())
        .map(|component| &component.descriptor)
}

/// Derive the workload schema from the package and its composed bases.
///
/// A base is composed if a published component of the package contains it. A composed base can
/// contain its own bases, and all their SQL runs with the one `search_path` of the component.
///
/// # Errors
///
/// Returns an error that names the package, its bases and their schemas if the SQL needs more than
/// one schema, or an error if a composed base or the schema of a package with SQL is absent.
pub fn deploy_runtime_schema(
    manifest: &wamn_component_policy::PackageManifest,
    manifests: &BTreeMap<wamn_package::PackageName, wamn_component_policy::PackageManifest>,
) -> anyhow::Result<Option<String>> {
    let package = &manifest.package.id;
    let mut members = BTreeMap::from([(package, declared_schemas(manifest))]);
    let mut visited = BTreeSet::new();
    let mut pending: Vec<_> = published_descriptors(manifest)
        .map(|component| (manifest, component))
        .collect();
    while let Some((member, component)) = pending.pop() {
        for dependency in member.base_dependencies.values() {
            if !component.embedded_bases.contains(&dependency.digest)
                || !visited.insert(dependency.digest)
            {
                continue;
            }
            let base = manifests
                .get(&dependency.package)
                .with_context(|| format!("missing base manifest {}", dependency.package))?;
            let component = published_descriptors(base)
                .find(|component| component.component_digest == dependency.digest)
                .with_context(|| {
                    format!(
                        "base {} has no component {}",
                        dependency.package, dependency.digest
                    )
                })?;
            members.insert(&base.package.id, declared_schemas(base));
            pending.push((base, component));
        }
    }
    let schemas: BTreeSet<_> = members.values().flatten().copied().collect();
    let mut names = schemas.into_iter();
    match (names.next(), names.next()) {
        (Some(schema), None) => Ok(Some(schema.to_owned())),
        (None, _) if manifest.declares_no_sql() || manifest.uses_only_base_sql() => Ok(None),
        (None, _) => anyhow::bail!("one runtime schema is required for package {package}"),
        (Some(_), Some(_)) => {
            let members = members
                .iter()
                .map(|(member, schemas)| format!("{member} uses {schemas:?}"))
                .collect::<Vec<_>>()
                .join(", ");
            anyhow::bail!(
                "package {package} and its composed bases need more than one runtime schema: {members}"
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use wamn_test_infrastructure::publish::source_manifest;

    #[test]
    fn built_tracker_routes_pass_attachment_planning() -> anyhow::Result<()> {
        let source =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/apps/wamn_issue_tracker");
        let path = wamn_build_output::package_manifest_path(&source);
        let bytes = std::fs::read(&path)
            .with_context(|| format!("read the built tracker manifest {}", path.display()))?;
        let manifest = wamn_component_policy::PackageManifest::from_slice(&bytes)?;
        let packages = BTreeMap::from([(manifest.package.id.clone(), manifest)]);
        let contracts = route_contracts(&packages);
        let deploy = packages
            .into_values()
            .next()
            .and_then(|package| package.deploy)
            .context("tracker has no compiled deployment")?;
        assert!(!deploy.routes.is_empty(), "tracker has no compiled routes");
        resolve_owned_route_methods(deploy.routes, &contracts)?;
        Ok(())
    }

    fn refresh_definition_hash(attachment: &mut ServingAttachment) {
        attachment.definition_hash = wamn_digest::canonical_json_sha256(&attachment.definition);
    }

    /// The contract of a route that reads nothing and names no revision or key.
    fn route_contract(type_: OperationType) -> RouteContract {
        RouteContract {
            type_,
            supports_changes: false,
            reads: BTreeSet::new(),
            revision: None,
            idempotency: None,
        }
    }

    fn fixture_route_contracts(
        attachments: &BTreeMap<wamn_package::canonical_name::CanonicalName, ServingAttachment>,
    ) -> RouteContracts {
        attachments
            .values()
            .map(|attachment| {
                (
                    (attachment.package_id.clone(), attachment.operation.clone()),
                    route_contract(OperationType::Command),
                )
            })
            .collect()
    }

    fn package_http_attachment(
        attachment_id: &str,
        package_id: &wamn_package::PackageName,
        component: &str,
        operation: &str,
        path: &str,
    ) -> ServingAttachment {
        let definition = serde_json::json!({
            "id": attachment_id,
            "type": "http",
            "route": {"path": path},
        });
        let definition_hash = wamn_digest::canonical_json_sha256(&definition);
        ServingAttachment {
            package_id: package_id.to_owned(),
            component: component.parse().unwrap(),
            operation: operation.parse().unwrap(),
            definition_hash,
            definition,
            auth_policy: serde_json::json!({"modes": ["pat"]}),
            registered_operation: Some(operation.parse().unwrap()),
        }
    }

    #[test]
    fn package_attachment_documents_preserve_owners() {
        let base = BTreeMap::from([
            (
                "first".parse().unwrap(),
                package_http_attachment(
                    "first",
                    &"source_fixture".parse().unwrap(),
                    "read",
                    "source-fixture:item/get@1.0.0",
                    "/items/get",
                ),
            ),
            (
                "second".parse().unwrap(),
                package_http_attachment(
                    "second",
                    &"source_fixture".parse().unwrap(),
                    "list",
                    "source-fixture:item/list@1.0.0",
                    "/items/list",
                ),
            ),
        ]);
        let overlay = BTreeMap::from([(
            "third".parse().unwrap(),
            package_http_attachment(
                "third",
                &"observer_fixture".parse().unwrap(),
                "read",
                "observer-fixture:item/get@3.0.0",
                "/observed/get",
            ),
        )]);
        let expected = base.iter().chain(&overlay).collect::<BTreeMap<_, _>>();
        let authored = merge_package_attachment_documents(vec![
            (PathBuf::from("source/attachments.json"), base.clone()),
            (PathBuf::from("observer/attachments.json"), overlay.clone()),
        ])
        .expect("distinct package attachment identities merge");
        assert_eq!(authored.iter().collect::<BTreeMap<_, _>>(), expected);
    }

    #[test]
    fn package_attachment_documents_refuse_duplicate_identity() {
        let base = package_http_attachment(
            "fixture-http",
            &"source_fixture".parse().unwrap(),
            "fixture_widget_update",
            "source-fixture:widget/update@1.0.0",
            "/widget/update",
        );
        let overlay = package_http_attachment(
            "fixture-http",
            &"observer_fixture".parse().unwrap(),
            "fixture_widget_update",
            "observer-fixture:widget/update@3.0.0",
            "/overlay/widget/update",
        );
        let error = merge_package_attachment_documents(vec![
            (
                PathBuf::from("apps/source_fixture/publication/attachments.json"),
                BTreeMap::from([("fixture-http".parse().unwrap(), base)]),
            ),
            (
                PathBuf::from("apps/observer_fixture/publication/attachments.json"),
                BTreeMap::from([("fixture-http".parse().unwrap(), overlay)]),
            ),
        ])
        .expect_err("one attachment identity cannot have two package owners");

        assert_eq!(error.type_, PublishManifestErrorType::DuplicateAttachmentId);
    }

    #[test]
    fn package_attachment_documents_refuse_route_collisions() {
        let first = package_http_attachment(
            "first-http",
            &"source_fixture".parse().unwrap(),
            "widget_get",
            "source-fixture:widget/get@1.0.0",
            "/widget/{id}",
        );
        let second = package_http_attachment(
            "second-http",
            &"observer_fixture".parse().unwrap(),
            "quality_load_widget_detail",
            "observer-fixture:quality/load-widget-detail@3.0.0",
            "/widget/{widget_id}",
        );
        let authored = merge_package_attachment_documents(vec![
            (
                PathBuf::from("apps/source_fixture/publication/attachments.json"),
                BTreeMap::from([("first-http".parse().unwrap(), first)]),
            ),
            (
                PathBuf::from("apps/observer_fixture/publication/attachments.json"),
                BTreeMap::from([("second-http".parse().unwrap(), second)]),
            ),
        ])
        .expect("distinct attachment identities merge before route validation");
        let contracts = fixture_route_contracts(&authored);
        let error = resolve_owned_route_methods(authored, &contracts)
            .expect_err("canonical route collisions remain refused after package merging");

        assert_eq!(error.type_, PublishManifestErrorType::Document);
    }

    #[test]
    fn route_resolution_refuses_authored_hosts() {
        let definition = serde_json::json!({
            "id": "fixture-http",
            "type": "http",
            "route": {"path": "/widget/get"},
        });
        let authored_hash = wamn_digest::canonical_json_sha256(&definition);
        let attachment = ServingAttachment {
            package_id: "source_fixture".parse().unwrap(),
            component: "widget".parse().unwrap(),
            operation: "source-fixture:widget/get@1.0.0".parse().unwrap(),
            definition_hash: authored_hash,
            definition,
            auth_policy: serde_json::json!({"modes": ["pat"]}),
            registered_operation: Some("source-fixture:widget/get@1.0.0".parse().unwrap()),
        };
        let authored = BTreeMap::from([("fixture-http".parse().unwrap(), attachment)]);

        let contracts = fixture_route_contracts(&authored);
        let resolved = resolve_owned_route_methods(authored.clone(), &contracts)
            .expect("a routed release needs no route host");
        assert!(
            resolved["fixture-http"].definition["route"]
                .get("host")
                .is_none(),
            "a release names no route host"
        );
        assert_ne!(resolved["fixture-http"].definition_hash, authored_hash);
        assert_eq!(
            resolved["fixture-http"].definition_hash,
            wamn_digest::canonical_json_sha256(&resolved["fixture-http"].definition)
        );

        let mut package_authored = authored.clone();
        package_authored
            .get_mut("fixture-http")
            .expect("the attachment exists")
            .definition["route"]["host"] = serde_json::json!("package.example");
        refresh_definition_hash(
            package_authored
                .get_mut("fixture-http")
                .expect("the attachment exists"),
        );
        let package_host = resolve_owned_route_methods(package_authored, &contracts)
            .expect_err("package content cannot author a hostname");
        assert_eq!(package_host.type_, PublishManifestErrorType::Document);

        let mut extra_route_field = authored;
        extra_route_field
            .get_mut("fixture-http")
            .expect("the attachment exists")
            .definition["route"]["port"] = serde_json::json!(443);
        refresh_definition_hash(
            extra_route_field
                .get_mut("fixture-http")
                .expect("the attachment exists"),
        );
        let extra = resolve_owned_route_methods(extra_route_field, &contracts)
            .expect_err("package route schema admits only a path");
        assert_eq!(extra.type_, PublishManifestErrorType::Document);
    }

    #[test]
    fn route_resolution_uses_the_operation_type() {
        let route = |id: &str, operation: &str, path: &str| {
            let attachment = package_http_attachment(
                id,
                &"source_fixture".parse().unwrap(),
                "widget",
                operation,
                path,
            );
            (id.parse().unwrap(), attachment)
        };
        let authored = BTreeMap::from([
            route("get-http", "source-fixture:widget/get@1.0.0", "/widget/get"),
            route(
                "query-http",
                "source-fixture:widget/query@1.0.0",
                "/widget/query",
            ),
            route(
                "load-http",
                "source-fixture:widget/load@1.0.0",
                "/widget/load",
            ),
            route(
                "update-http",
                "source-fixture:widget/update@1.0.0",
                "/widget/update",
            ),
            route(
                "record-http",
                "source-fixture:widget/record@1.0.0",
                "/widget/record",
            ),
            (
                "graph-http".parse().unwrap(),
                package_http_attachment(
                    "graph-http",
                    &"source_fixture".parse().unwrap(),
                    "widget_flow",
                    "source-fixture:widget/flow@1.0.0",
                    "/widget/flow",
                ),
            ),
        ]);
        let types: RouteContracts = [
            ("widget/get", OperationType::Get),
            ("widget/query", OperationType::Query),
            ("widget/load", OperationType::Projection),
            ("widget/update", OperationType::Update),
            ("widget/record", OperationType::Command),
            ("widget/flow", OperationType::Command),
        ]
        .into_iter()
        .map(|(operation, type_)| {
            (
                (
                    "source_fixture".parse().unwrap(),
                    format!("source-fixture:{operation}@1.0.0").parse().unwrap(),
                ),
                route_contract(type_),
            )
        })
        .collect();
        let resolved = resolve_owned_route_methods(authored.clone(), &types)
            .expect("every route resolves a method");
        for (id, attachment) in &authored {
            let contract = &types[&(attachment.package_id.clone(), attachment.operation.clone())];
            let method = match contract.type_ {
                OperationType::Get | OperationType::Query | OperationType::Projection => "GET",
                _ => "POST",
            };
            assert_eq!(
                resolved[id].definition["route"]["method"].as_str(),
                Some(method),
                "{id}"
            );
        }

        let unknown = resolve_owned_route_methods(authored.clone(), &BTreeMap::new())
            .expect_err("a route to an operation with no contract type refuses");
        assert_eq!(unknown.type_, PublishManifestErrorType::PackageManifest);

        let mut authored_method = authored;
        let get = authored_method
            .get_mut("get-http")
            .expect("the attachment exists");
        get.definition["route"]["method"] = serde_json::json!("GET");
        refresh_definition_hash(get);
        let refusal = resolve_owned_route_methods(authored_method, &types)
            .expect_err("an authored method refuses");
        assert_eq!(refusal.type_, PublishManifestErrorType::Document);
    }

    #[test]
    fn runtime_schema_follows_relations_instead_of_the_app_name() {
        let mut manifest = source_manifest();
        manifest.custom_operations.clear();
        manifest.internal_relations.clear();
        let manifests = BTreeMap::new();
        for model in manifest.models.values_mut() {
            model.schema = "own_schema".parse().unwrap();
        }
        assert_eq!(
            deploy_runtime_schema(&manifest, &manifests)
                .unwrap()
                .as_deref(),
            Some("own_schema")
        );
        for model in manifest.models.values_mut() {
            model.schema = "base_schema".parse().unwrap();
            model.owner = "base_package".parse().unwrap();
        }
        assert_eq!(
            deploy_runtime_schema(&manifest, &manifests)
                .unwrap()
                .as_deref(),
            Some("base_schema")
        );
        let mut extra = manifest.models.values().next().unwrap().clone();
        extra.schema = "other_schema".parse().unwrap();
        manifest.models.insert("other".parse().unwrap(), extra);
        assert!(deploy_runtime_schema(&manifest, &manifests).is_err());
    }

    /// The digest of the one component of a base package.
    fn component_digest(package: &str) -> wamn_digest::Digest {
        wamn_digest::bytes_sha256(package.as_bytes())
    }

    /// Resolve the schema of a package in `own_schema` that pins one base in `base_schema`.
    /// Its component contains the `embedded` bases.
    fn schema_with_base(
        base_schema: &str,
        embedded: &[wamn_digest::Digest],
    ) -> anyhow::Result<Option<String>> {
        schema_with_bases(&[("base_package", base_schema, embedded)])
    }

    /// Resolve the schema of a package in `own_schema` with its `bases`.
    fn schema_with_bases(
        bases: &[(&str, &str, &[wamn_digest::Digest])],
    ) -> anyhow::Result<Option<String>> {
        let (manifest, manifests) = package_with_bases(bases);
        deploy_runtime_schema(&manifest, &manifests)
    }

    /// Build a package in `own_schema` and its bases. Each member pins the next base, given as
    /// its package, its schema and the digests of the bases that the pinning component contains.
    fn package_with_bases(
        bases: &[(&str, &str, &[wamn_digest::Digest])],
    ) -> (
        wamn_component_policy::PackageManifest,
        BTreeMap<wamn_package::PackageName, wamn_component_policy::PackageManifest>,
    ) {
        let mut source = source_manifest();
        source.custom_operations.clear();
        source.internal_relations.clear();
        let in_schema = |schema: &str| {
            let mut manifest = source.clone();
            for model in manifest.models.values_mut() {
                model.schema = schema.parse().unwrap();
            }
            manifest
        };
        let publish = |manifest: &mut wamn_component_policy::PackageManifest,
                       embedded: &[wamn_digest::Digest]| {
            let digest = component_digest(manifest.package.id.as_str());
            let component = wamn_package::manifest::deploy::PublishedComponent {
                descriptor: wamn_component_policy::ComponentDescriptor {
                    component: "member".parse().unwrap(),
                    interface_version: "0.1.0".parse().unwrap(),
                    component_digest: digest,
                    operations: BTreeMap::new(),
                    imports: Vec::new(),
                    imports_fingerprint: wamn_digest::canonical_json_sha256(&serde_json::json!([])),
                    effects: Vec::new(),
                    connections: Vec::new(),
                    embedded_bases: embedded.iter().copied().collect(),
                },
                image_digest: digest,
            };
            manifest.deploy = Some(wamn_package::manifest::deploy::CompiledDeploy {
                routes: BTreeMap::new(),
                declarations: BTreeMap::new(),
                components: BTreeMap::from([("member".parse().unwrap(), component)]),
                base_packages: BTreeMap::new(),
            });
        };
        let mut manifests = BTreeMap::new();
        let mut dependencies = BTreeMap::new();
        let mut contained: &[wamn_digest::Digest] = &[];
        for (package, schema, embedded) in bases.iter().rev() {
            let mut base = in_schema(schema);
            base.package.id = package.parse().unwrap();
            base.base_dependencies = dependencies;
            publish(&mut base, contained);
            contained = embedded;
            dependencies = BTreeMap::from([(
                "base".parse().unwrap(),
                wamn_package::manifest::BaseDependencyRequirement {
                    package: base.package.id.clone(),
                    version: base.package.version.clone(),
                    digest: component_digest(package),
                    operations: vec!["item.record".parse().unwrap()],
                },
            )]);
            manifests.insert(base.package.id.clone(), base);
        }
        let mut manifest = in_schema("own_schema");
        manifest.base_dependencies = dependencies;
        publish(&mut manifest, contained);
        (manifest, manifests)
    }

    #[test]
    fn composed_base_in_another_schema_is_refused() {
        let error = schema_with_base("base_schema", &[component_digest("base_package")])
            .unwrap_err()
            .to_string();
        let package = source_manifest().package.id;
        for name in [
            package.as_str(),
            "own_schema",
            "base_package",
            "base_schema",
        ] {
            assert!(error.contains(name), "{name} is absent from: {error}");
        }
    }

    #[test]
    fn base_of_a_composed_base_in_another_schema_is_refused() {
        let error = schema_with_bases(&[
            (
                "base_package",
                "own_schema",
                &[component_digest("base_package")],
            ),
            (
                "deep_package",
                "deep_schema",
                &[component_digest("deep_package")],
            ),
        ])
        .unwrap_err()
        .to_string();
        for name in ["deep_package", "deep_schema"] {
            assert!(error.contains(name), "{name} is absent from: {error}");
        }
    }

    #[test]
    fn composed_base_in_the_same_schema_is_accepted() {
        let schema = schema_with_base("own_schema", &[component_digest("base_package")]).unwrap();
        assert_eq!(schema.as_deref(), Some("own_schema"));
    }

    #[test]
    fn pinned_base_that_is_not_embedded_does_not_count() {
        let schema = schema_with_base("base_schema", &[]).unwrap();
        assert_eq!(schema.as_deref(), Some("own_schema"));
    }

    #[test]
    fn package_without_its_own_sql_uses_the_schema_of_an_embedded_base_only() {
        let embedded: &[_] = &[component_digest("base_package")];
        for (embedded, expected) in [(&[][..], None), (embedded, Some("base_schema"))] {
            let (mut manifest, manifests) =
                package_with_bases(&[("base_package", "base_schema", embedded)]);
            manifest.models.clear();
            let schema = deploy_runtime_schema(&manifest, &manifests).unwrap();
            assert_eq!(schema.as_deref(), expected);
        }
    }

    #[test]
    fn overlay_with_only_a_handler_without_sql_needs_no_schema() {
        let (mut manifest, manifests) = package_with_bases(&[("base_package", "base_schema", &[])]);
        manifest.models.clear();
        manifest.custom_operations = serde_json::from_value(serde_json::json!({"item.observe": {
            "type": "event_handler", "transaction": "explicit_per_input", "visibility": "private", "input": {"fields": []},
            "role": "admin", "topics": ["base_package.wamn.cdc.item.insert"]
        }}))
        .unwrap();
        assert_eq!(deploy_runtime_schema(&manifest, &manifests).unwrap(), None);
    }
}
