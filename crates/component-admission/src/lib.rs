//! Validate component bytes for library admission and release publication.

use anyhow::Context as _;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use wamn_package::canonical_name::CanonicalName;
use wamn_package::registered_operation::RegisteredOperation;

use wamn_component_policy::{
    AdmittedComponentEffect, ComponentAdmission, ComponentAdmissionRequest, ComponentDescriptor,
    is_app_operation_import, normalize_component_fact,
};
use wamn_engine::build_engine;
use wamn_engine::operation::node_types;
use wash_runtime::engine::Engine;
use wash_runtime::wasmtime;
use wash_runtime::wasmtime::component::types::{self, ComponentFunc, ComponentItem};
use wash_runtime::wasmtime::component::{Component, Type};

const NODE_HANDLER: &str = "wamn:node/handler@0.2.0";
const HANDLER_SIGNATURE: &str =
    "wamn:node/handler@0.2.0::run(node-context, string) -> result<emission, node-error>";

/// Component admission using the default engine configuration.
#[derive(Debug)]
pub struct EngineComponentAdmission;

impl ComponentAdmission for EngineComponentAdmission {
    fn admit_with_handlers(
        &self,
        bytes: &[u8],
        request: ComponentAdmissionRequest,
        handlers: &BTreeSet<RegisteredOperation>,
    ) -> anyhow::Result<ComponentDescriptor> {
        let engine = build_engine(&[])?;
        validate_with_handlers(&engine, bytes, request, handlers).map_err(Into::into)
    }
}

/// Contextual refusal from the byte-to-catalog-fact boundary.
#[derive(Debug)]
pub struct ComponentAdmissionError {
    component: Box<str>,
    source: anyhow::Error,
}

impl ComponentAdmissionError {
    fn new(component: &str, source: impl Into<anyhow::Error>) -> Self {
        Self {
            component: component.into(),
            source: source.into(),
        }
    }
}

impl fmt::Display for ComponentAdmissionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "component {:?} admission refused: {}",
            self.component, self.source
        )
    }
}

impl std::error::Error for ComponentAdmissionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}

/// Validate exact component bytes and return their sealed descriptor.
///
/// This function performs no network, storage, clock, or publication work. The
/// caller supplies the configured validation engine, exact bytes, declaration,
/// and the closed platform import set. Publication is the separate owner of
/// persisting a successful result — both halves of it: the library fact and the
/// portable connection requirements the declaration's aliases describe.
pub fn validate_component_admission(
    engine: &Engine,
    component_bytes: &[u8],
    request: ComponentAdmissionRequest,
) -> Result<ComponentDescriptor, ComponentAdmissionError> {
    validate_with_handlers(engine, component_bytes, request, &BTreeSet::new())
}

fn validate_with_handlers(
    engine: &Engine,
    component_bytes: &[u8],
    request: ComponentAdmissionRequest,
    handlers: &BTreeSet<RegisteredOperation>,
) -> Result<ComponentDescriptor, ComponentAdmissionError> {
    let component_name = request.declaration.component.clone();
    let component = Component::new(engine.inner(), component_bytes)
        .map_err(|source| ComponentAdmissionError::new(component_name.as_str(), source))?;
    let raw = component.engine();
    let component_type = component.component_type();
    let embedded = embedded_components(component_bytes)
        .map_err(|source| ComponentAdmissionError::new(component_name.as_str(), source))?;
    let declared = check_exports(
        &component_type,
        raw,
        &request.declaration,
        &embedded,
        handlers,
    )?;
    let imports = check_imports(&component_type, raw, &request, &embedded, &declared)?;

    let component_digest = wamn_digest::bytes_sha256(component_bytes);
    let effects = derive_effects(&imports);
    let mut descriptor =
        normalize_component_fact(request.declaration, component_digest, imports, effects)
            .map_err(|source| ComponentAdmissionError::new(component_name.as_str(), source))?;
    descriptor.embedded_bases = embedded
        .members
        .iter()
        .map(|(digest, _)| *digest)
        .filter(|digest| request.base_digests.contains(digest))
        .collect();
    Ok(descriptor)
}

fn check_run_signature(
    raw: &wasmtime::Engine,
    component_type: &types::Component,
    reference_run: &mut Option<ComponentFunc>,
    event: bool,
    export: &str,
    item: &ComponentItem,
) -> anyhow::Result<()> {
    let ComponentItem::ComponentInstance(instance) = item else {
        anyhow::bail!("item is not an interface instance");
    };
    let Some(run) = instance.get_export(raw, "run") else {
        anyhow::bail!("interface does not export run");
    };
    let ComponentItem::ComponentFunc(run) = run.ty else {
        anyhow::bail!("interface member run is not a component function");
    };
    if event {
        let reference = match reference_run {
            Some(run) => run,
            None => reference_run.insert(reference_function(raw, "wamn:reference/handler")?),
        };
        anyhow::ensure!(
            run.async_()
                && run.params().eq(reference.params())
                && run.results().eq(reference.results()),
            "expected async run(input: event-input) -> result<_, node-error>"
        );
        return Ok(());
    }
    let params: Vec<_> = run.params().collect();
    if params
        .get(1)
        .is_some_and(|(_, ty)| !matches!(ty, Type::String))
    {
        anyhow::ensure!(run.async_(), "typed operations must be async");
        anyhow::ensure!(
            params.len() == 2,
            "typed operation must accept node-context and one input"
        );
        anyhow::ensure!(
            matches!(params[1].1, Type::List(_) | Type::Record(_)),
            "typed operation input must be an owned list or record"
        );
        anyhow::ensure!(
            owned_operation_value(&params[1].1),
            "typed operations cannot transfer store-owned resources"
        );
        let results: Vec<_> = run.results().collect();
        let [Type::Result(result)] = results.as_slice() else {
            anyhow::bail!("typed operation must return one result");
        };
        let handler = match reference_run {
            Some(run) => run,
            None => reference_run.insert(reference_function(raw, NODE_HANDLER)?),
        };
        anyhow::ensure!(
            params[0].1 == handler.params().next().expect("node context").1,
            "typed operation must accept node-context"
        );
        let Some(Type::Result(reference_result)) = handler.results().next() else {
            anyhow::bail!("node reference must return result")
        };
        anyhow::ensure!(
            result.err() == reference_result.err(),
            "typed operation must retain node-error"
        );
        anyhow::ensure!(
            matches!(result.ok(), Some(Type::List(_) | Type::Record(_)))
                && result.ok().as_ref().is_some_and(owned_operation_value),
            "typed operation must return an owned list or record"
        );
        return Ok(());
    }
    if run.async_() && export == NODE_HANDLER {
        anyhow::bail!("run uses the async ABI without a typed contract");
    }
    run.typecheck::<
        (&node_types::NodeContext, &str),
        (Result<node_types::Emission, node_types::NodeError>,),
    >(&component_type.instance_type())
    .map_err(anyhow::Error::from)
}

fn reference_function(raw: &wasmtime::Engine, export: &str) -> anyhow::Result<ComponentFunc> {
    // Derive context and refusal types from the same WIT as the host bindings.
    let reference = Component::new(
        raw,
        include_bytes!(concat!(env!("OUT_DIR"), "/node-contract.wasm")),
    )?;
    let ComponentItem::ComponentInstance(handler) = reference
        .component_type()
        .get_export(raw, export)
        .context("node reference has no handler")?
        .ty
    else {
        anyhow::bail!("node reference handler is not an interface")
    };
    let ComponentItem::ComponentFunc(handler) = handler
        .get_export(raw, "run")
        .context("node reference has no run")?
        .ty
    else {
        anyhow::bail!("node reference run is not a function")
    };
    Ok(handler)
}

fn check_exports(
    component_type: &types::Component,
    raw: &wasmtime::Engine,
    declaration: &wamn_package::ComponentDeclaration,
    embedded: &EmbeddedComponents,
    handlers: &BTreeSet<RegisteredOperation>,
) -> Result<BTreeSet<CanonicalName>, ComponentAdmissionError> {
    let component_name = declaration.component.as_str();
    let declared_exports: BTreeSet<_> = declaration.operations.keys().cloned().collect();
    let byte_exports: BTreeSet<_> = component_type
        .exports(raw)
        .map(|(name, _)| name.parse::<CanonicalName>())
        .collect::<Result<BTreeSet<_>, _>>()
        .map_err(|source| ComponentAdmissionError::new(component_name, source))?;
    let missing: Vec<_> = declared_exports
        .difference(&byte_exports)
        .cloned()
        .collect();
    // A composed component re-exports the interfaces of its embedded members,
    // because the overlay's exports name their types. The host routes only to
    // declared operations, so an export of an embedded member is inert.
    let extra: Vec<_> = byte_exports
        .difference(&declared_exports)
        .filter(|export| !embedded.exports.contains(export.as_str()))
        .cloned()
        .collect();
    if !missing.is_empty() || !extra.is_empty() {
        return Err(ComponentAdmissionError::new(
            component_name,
            anyhow::anyhow!(
                "declared handler exports differ from component bytes: missing={missing:?}, extra={extra:?}"
            ),
        ));
    }
    // Only typed exports need the reference. Reuse it for all of them.
    let mut reference_run = None;
    let mut event_run = None;
    for export in &declared_exports {
        let item = component_type
            .get_export(raw, export.as_str())
            .expect("the byte exports contain every declared operation");
        let event = handlers.contains(export.as_str());
        if event && !declaration.operations[export].output_ports.is_empty() {
            return Err(ComponentAdmissionError::new(
                component_name,
                anyhow::anyhow!("event handler {export} has output ports"),
            ));
        }
        check_run_signature(
            raw,
            component_type,
            if event {
                &mut event_run
            } else {
                &mut reference_run
            },
            event,
            export.as_str(),
            &item.ty,
        )
        .map_err(|error| {
            operation_signature_mismatch(component_name, export.as_str(), event, error)
        })?;
    }
    Ok(declared_exports)
}

fn check_imports(
    component_type: &types::Component,
    raw: &wasmtime::Engine,
    request: &ComponentAdmissionRequest,
    embedded: &EmbeddedComponents,
    declared_exports: &BTreeSet<CanonicalName>,
) -> Result<Vec<String>, ComponentAdmissionError> {
    let component_name = request.declaration.component.as_str();
    // Two named instances of one interface share one platform import entry.
    let imports = component_type
        .imports(raw)
        .map(|(name, item)| wamn_component_policy::instance_type(name, item.implements).to_owned())
        .collect::<Vec<_>>();
    // An application's components compose at build into one component, so a
    // call to a base is not an import. A direct member that exports an
    // application operation interface this component does not declare is a composed
    // base, and it must be a base the package manifest pins, unchanged.
    let unpinned_bases = embedded
        .members
        .iter()
        .filter(|(digest, exports)| {
            !request.base_digests.contains(digest)
                && exports.iter().any(|export| {
                    export.contains(':')
                        && is_app_operation_import(export)
                        && !declared_exports.contains(export.as_str())
                })
        })
        .map(|(digest, _)| *digest)
        .collect::<BTreeSet<_>>();
    if !unpinned_bases.is_empty() {
        return Err(ComponentAdmissionError::new(
            component_name,
            anyhow::anyhow!(
                "composed bases are not pinned in the package manifest's base_dependencies: {unpinned_bases:?}"
            ),
        ));
    }
    // A dependency composes into the bytes, so no application operation
    // remains an import.
    let byte_dependency_imports = imports
        .iter()
        .filter(|name| is_app_operation_import(name))
        .cloned()
        .collect::<BTreeSet<_>>();
    if !byte_dependency_imports.is_empty() {
        return Err(ComponentAdmissionError::new(
            component_name,
            anyhow::anyhow!(
                "declared operation dependencies differ from component imports: extra={byte_dependency_imports:?}"
            ),
        ));
    }
    wamn_component_policy::analyze_project(
        &imports,
        &request.admitted_platform_packages,
        component_name,
    )
    .map_err(|source| ComponentAdmissionError::new(component_name, source))?;
    Ok(imports)
}

// Nested calls use separate stores. Only owned values can cross that boundary.
fn owned_operation_value(ty: &Type) -> bool {
    match ty {
        Type::Own(_) | Type::Borrow(_) | Type::Future(_) | Type::Stream(_) | Type::ErrorContext => {
            false
        }
        Type::List(list) => owned_operation_value(&list.ty()),
        Type::FixedLengthList(list) => owned_operation_value(&list.ty()),
        Type::Map(map) => owned_operation_value(&map.key()) && owned_operation_value(&map.value()),
        Type::Record(record) => record
            .fields()
            .all(|field| owned_operation_value(&field.ty)),
        Type::Tuple(tuple) => tuple.types().all(|ty| owned_operation_value(&ty)),
        Type::Variant(variant) => variant
            .cases()
            .all(|case| case.ty.as_ref().is_none_or(owned_operation_value)),
        Type::Option(option) => owned_operation_value(&option.ty()),
        Type::Result(result) => {
            result.ok().as_ref().is_none_or(owned_operation_value)
                && result.err().as_ref().is_none_or(owned_operation_value)
        }
        _ => true,
    }
}

fn operation_signature_mismatch(
    component: &str,
    export: &str,
    event: bool,
    detail: impl fmt::Display,
) -> ComponentAdmissionError {
    let signature = if event {
        "async run(input: event-input) -> result<_, node-error>"
    } else {
        HANDLER_SIGNATURE
    };
    ComponentAdmissionError::new(
        component,
        anyhow::anyhow!("operation export {export:?} does not match {signature}: {detail}"),
    )
}

/// Group audited effect interfaces by their package.
fn derive_effects(imports: &[String]) -> Vec<AdmittedComponentEffect> {
    let mut grouped: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    for name in imports {
        // The registry matches both the package and the version.
        if wamn_component_policy::import_posture(name)
            == Some(wamn_component_policy::Posture::Effect)
        {
            grouped
                .entry(wamn_component_policy::import_pkg(name))
                .or_default()
                .insert(name.to_owned());
        }
    }
    grouped
        .into_iter()
        .map(|(package, interfaces)| AdmittedComponentEffect {
            package: package
                .parse()
                .expect("an admitted WIT package has a canonical name"),
            interfaces: interfaces.into_iter().collect(),
        })
        .collect()
}

/// The components nested in a composed component.
///
/// A composed component defines each member as a nested component section. The
/// section holds the member's exact bytes, so its digest is the member's
/// admitted digest.
#[derive(Debug, Default)]
struct EmbeddedComponents {
    /// The names that any nested component exports.
    exports: BTreeSet<String>,
    /// The digest and export names of each direct member.
    members: Vec<(wamn_digest::Digest, Vec<String>)>,
}

fn embedded_components(component_bytes: &[u8]) -> anyhow::Result<EmbeddedComponents> {
    let mut embedded = EmbeddedComponents::default();
    let mut depth = 0_usize;
    for payload in wasmparser::Parser::new(0).parse_all(component_bytes) {
        match payload? {
            wasmparser::Payload::ComponentSection {
                unchecked_range, ..
            } => {
                let start = usize::try_from(unchecked_range.start)?;
                let end = usize::try_from(unchecked_range.end)?;
                let member = component_bytes
                    .get(start..end)
                    .ok_or_else(|| anyhow::anyhow!("a nested component section is out of range"))?;
                let exports = top_level_exports(member)?;
                embedded.exports.extend(exports.iter().cloned());
                if depth == 0 {
                    embedded
                        .members
                        .push((wamn_digest::bytes_sha256(member), exports));
                }
                depth += 1;
            }
            wasmparser::Payload::ModuleSection { .. } => depth += 1,
            wasmparser::Payload::End(_) => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    Ok(embedded)
}

/// The export names of one component, without those of its nested members.
fn top_level_exports(component_bytes: &[u8]) -> anyhow::Result<Vec<String>> {
    let mut exports = Vec::new();
    let mut depth = 0_usize;
    for payload in wasmparser::Parser::new(0).parse_all(component_bytes) {
        match payload? {
            wasmparser::Payload::ModuleSection { .. }
            | wasmparser::Payload::ComponentSection { .. } => depth += 1,
            wasmparser::Payload::End(_) => depth = depth.saturating_sub(1),
            wasmparser::Payload::ComponentExportSection(section) if depth == 0 => {
                for export in section {
                    exports.push(export?.name.name.to_owned());
                }
            }
            _ => {}
        }
    }
    Ok(exports)
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use wamn_component_policy::ProjectImportError;
    use wamn_package::{
        ComponentDeclaration, ComponentOperationDeclaration, ComponentParameterDeclaration,
        ComponentPortDeclaration,
    };
    use wit_component::{ComponentEncoder, StringEncoding, dummy_module, embed_component_metadata};
    use wit_parser::{LiftLowerAbi, ManglingAndAbi, Resolve};

    use super::*;

    const OPERATION: &str = "wamn:node/handler@0.2.0";
    const ASYNC_HANDLER_OPERATION: &str = "wamn:node/async-handler@0.2.0";

    // Every node component imports this: the handler signature is written in
    // terms of the ABI's own types, so the import is structural, carries no
    // application dependency and leaves the host not at all. It is filtered
    // out of the operation-dependency comparison and reaches component policy
    // like any other non-dependency import.
    const NODE_TYPES_IMPORT: &str = "wamn:node/types@0.2.0";

    const DEPENDENCY_WITS: [(&str, &str); 9] = [
        (
            "wamn-event.wit",
            include_str!("../../../wit/wamn-event/package.wit"),
        ),
        (
            "events.wit",
            r"package sample:events@1.0.0;
            interface track {
                use wamn:event/event@0.1.0.{event-input};
                use wamn:node/types@0.2.0.{node-error};
                run: async func(input: event-input) -> result<_, node-error>;
            }",
        ),
        (
            "modbus.wit",
            "package wamn:modbus@1.0.0; interface read { read-registers: func(addr: u16, count: u16) -> result<list<u16>, string>; }",
        ),
        (
            "wamn-integration.wit",
            include_str!("../../../wit/wamn-integration/package.wit"),
        ),
        (
            "wasi-clocks.wit",
            "package wasi:clocks@0.2.12; interface monotonic-clock { now: func() -> u64; }",
        ),
        (
            // The interface carries a function ON PURPOSE. An EMPTY interface
            // has nothing to import, so the component encoder elides the
            // import entirely and the fixture silently stops carrying the
            // surface the test names.
            "wasi-sockets.wit",
            "package wasi:sockets@0.2.3; interface tcp { connect: func(); }",
        ),
        (
            "wamn-connection.wit",
            "package wamn:connection@0.1.0; interface http { send: func(); }",
        ),
        (
            "wamn-postgres.wit",
            "package wamn:postgres@0.4.0; interface statements { run: func(); }",
        ),
        (
            "platform-fixture.wit",
            "package platform-fixture:widget@1.0.0; \
             interface record-batch { \
               use wamn:node/types@0.2.0.{node-context, emission, node-error}; \
               run: func(ctx: node-context, input: string) -> result<emission, node-error>; \
             }",
        ),
    ];

    const DEPENDENCY_OPERATION: &str = "platform-fixture:widget/record-batch@1.0.0";

    fn component_bytes(imports: &str) -> Vec<u8> {
        component_bytes_with_exports(imports, "")
    }

    fn component_bytes_with_exports(imports: &str, extra_exports: &str) -> Vec<u8> {
        component_bytes_with_abi(imports, extra_exports, ManglingAndAbi::Standard32)
    }

    /// The same fixture with a chosen lift/lower ABI, so an ASYNC-LIFTED
    /// export can be built: the legacy mangling with the async-callback ABI
    /// lifts every export `async`.
    fn component_bytes_with_abi(
        imports: &str,
        extra_exports: &str,
        abi: ManglingAndAbi,
    ) -> Vec<u8> {
        component_bytes_exporting(OPERATION, imports, extra_exports, abi)
    }

    /// The fixture with a chosen handler interface as its operation export.
    fn component_bytes_exporting(
        operation: &str,
        imports: &str,
        extra_exports: &str,
        abi: ManglingAndAbi,
    ) -> Vec<u8> {
        try_component_bytes_exporting(operation, imports, extra_exports, abi)
            .expect("fixture component encodes")
    }

    /// The same, handing back the encoder's verdict: a shape the component
    /// model itself refuses never reaches admission.
    fn try_component_bytes_exporting(
        operation: &str,
        imports: &str,
        extra_exports: &str,
        abi: ManglingAndAbi,
    ) -> anyhow::Result<Vec<u8>> {
        let mut resolve = Resolve::new();
        resolve
            .push_str(
                "wamn-node.wit",
                include_str!("../../../wit/wamn-node/package.wit"),
            )
            .expect("the live node WIT parses");
        for (name, wit) in DEPENDENCY_WITS {
            resolve
                .push_str(name, wit)
                .expect("fixture dependency parses");
        }
        let fixture = format!(
            "package test:component@1.0.0; world fixture {{ {imports} export {operation}; {extra_exports} }}"
        );
        let package = resolve
            .push_str("fixture.wit", &fixture)
            .expect("fixture world parses");
        let world = resolve
            .select_world(&[package], Some("fixture"))
            .expect("fixture world resolves");
        let mut module = dummy_module(&resolve, world, abi);
        embed_component_metadata(&mut module, &resolve, world, StringEncoding::UTF8)
            .expect("fixture component metadata embeds");
        ComponentEncoder::default()
            .module(&module)
            .expect("fixture core module is accepted")
            .validate(true)
            .encode()
    }

    fn request() -> ComponentAdmissionRequest {
        ComponentAdmissionRequest {
            declaration: ComponentDeclaration {
                edge_connections: false,
                connections: Vec::new(),
                target: wamn_package::PackageCoordinate::new(
                    "orders".parse().unwrap(),
                    "1.0.0".parse().unwrap(),
                ),
                component: "transform".parse().unwrap(),
                interface_version: "0.1.0".parse().unwrap(),
                operations: BTreeMap::from([(
                    OPERATION.parse().unwrap(),
                    ComponentOperationDeclaration {
                        committed_result_schema: None,
                        registered_operation: None,
                        input_ports: vec![ComponentPortDeclaration {
                            name: "input".parse().unwrap(),
                            schema: json!({"type": "object"}),
                        }],
                        output_ports: vec![ComponentPortDeclaration {
                            name: "main".parse().unwrap(),
                            schema: json!({"type": "object"}),
                        }],
                        parameters: vec![ComponentParameterDeclaration {
                            name: "mapping".parse().unwrap(),
                            schema: json!({"type": "object"}),
                            required: true,
                        }],
                    },
                )]),
            },
            admitted_platform_packages: BTreeSet::new(),
            base_digests: BTreeSet::new(),
        }
    }

    #[test]
    fn app_byte_admission_grants_modbus_but_refuses_private_binding() {
        let engine = build_engine(&[]).expect("engine");
        let bytes = component_bytes("import wamn:modbus/read@1.0.0;");
        let mut granted = request();
        granted
            .admitted_platform_packages
            .insert("wamn:modbus".to_owned());
        validate_component_admission(&engine, &bytes, granted.clone())
            .expect("modbus grant admits");
        let error = validate_component_admission(&engine, &bytes, request())
            .expect_err("modbus needs a grant");
        assert!(error.source.is::<ProjectImportError>(), "{error}");
        assert!(
            error.to_string().contains("wamn:modbus/read@1.0.0"),
            "{error}"
        );
        let bytes = component_bytes("import wamn:integration/bound@0.1.0;");
        let error = validate_component_admission(&engine, &bytes, granted)
            .expect_err("private binding never reaches applications");
        assert!(error.source.is::<ProjectImportError>(), "{error}");
        assert!(
            error.to_string().contains("wamn:integration/bound@0.1.0"),
            "{error}"
        );
    }

    /// The request with `base` pinned as a base of the package.
    fn request_pinning(base: &[u8]) -> ComponentAdmissionRequest {
        ComponentAdmissionRequest {
            base_digests: BTreeSet::from([wamn_digest::bytes_sha256(base)]),
            ..request()
        }
    }

    /// The base component that exports the dependency operation.
    fn base_bytes() -> Vec<u8> {
        component_bytes_exporting(DEPENDENCY_OPERATION, "", "", ManglingAndAbi::Standard32)
    }

    /// Append `member` to `outer` as a nested component section, unchanged.
    ///
    /// This is the one structural fact admission reads from a composition:
    /// the member's exact bytes inside the composed bytes.
    fn composed(outer: &[u8], member: &[u8]) -> Vec<u8> {
        let mut bytes = outer.to_vec();
        bytes.push(4);
        let mut size = member.len();
        loop {
            let byte = u8::try_from(size & 0x7f).expect("seven bits fit in a byte");
            size >>= 7;
            bytes.push(if size == 0 { byte } else { byte | 0x80 });
            if size == 0 {
                break;
            }
        }
        bytes.extend_from_slice(member);
        bytes
    }

    #[test]
    fn declaration_and_byte_handler_export_sets_must_match_exactly() {
        let engine = build_engine(&[]).expect("engine builds");
        let missing = wat::parse_str("(component)").expect("empty component encodes");
        let error = validate_component_admission(&engine, &missing, request())
            .expect_err("missing declared handler export refuses");
        let message = error.to_string();
        assert!(
            message.contains("missing=[") && message.contains(OPERATION),
            "{message}"
        );

        let extra = wat::parse_str(format!(
            r#"(component
                (instance $first)
                (instance $second)
                (export "{OPERATION}" (instance $first))
                (export "orders:purchase-order/query@1.0.0" (instance $second))
            )"#
        ))
        .expect("extra-export component encodes");
        let error = validate_component_admission(&engine, &extra, request())
            .expect_err("undeclared handler export refuses");
        assert!(
            error
                .to_string()
                .contains("orders:purchase-order/query@1.0.0"),
            "{error}"
        );
    }

    #[test]
    fn operation_export_must_have_the_live_handler_signature() {
        let engine = build_engine(&[]).expect("engine builds");
        let wrong = wat::parse_str(format!(
            r#"(component
                (instance $wrong)
                (export "{OPERATION}" (instance $wrong))
            )"#
        ))
        .expect("wrong-signature component encodes");
        let error = validate_component_admission(&engine, &wrong, request())
            .expect_err("an export without the live handler signature refuses");
        assert!(
            error.to_string().contains("interface does not export run"),
            "{error}"
        );
    }

    #[test]
    fn malformed_component_bytes_refuse_before_admission() {
        let engine = build_engine(&[]).expect("engine builds");
        let mut bytes = component_bytes("");
        validate_component_admission(&engine, &bytes, request()).expect("the component admits");
        bytes.push(1);
        validate_component_admission(&engine, &bytes, request())
            .expect_err("malformed bytes must refuse");
    }

    /// RULED wamn-362o.46: an async node exports wamn:node/async-handler and
    /// lifts `run` async; the pin admits the lift THERE, and the type test is
    /// the same one handler.run passes.
    #[test]
    fn an_async_lifted_run_on_async_handler_is_admitted() {
        let engine = build_engine(&[]).expect("engine builds");
        let bytes = component_bytes_exporting(
            ASYNC_HANDLER_OPERATION,
            "",
            "",
            ManglingAndAbi::Legacy(LiftLowerAbi::AsyncCallback),
        );
        let mut request = request();
        let operation = request
            .declaration
            .operations
            .remove(OPERATION)
            .expect("the fixture declares the handler operation");
        request
            .declaration
            .operations
            .insert(ASYNC_HANDLER_OPERATION.parse().unwrap(), operation);
        // The fixture's lift is asserted, not assumed: the dummy builder
        // applies the async ABI only where the type allows it, so a test that
        // skipped this test would pass on a sync lift and show nothing.
        let component = Component::new(engine.inner(), &bytes).expect("fixture instantiates");
        let raw = component.engine();
        let ComponentItem::ComponentInstance(instance) = component
            .component_type()
            .get_export(raw, ASYNC_HANDLER_OPERATION)
            .expect("the async handler interface is exported")
            .ty
        else {
            panic!("the async handler export is not an interface instance");
        };
        let ComponentItem::ComponentFunc(run) =
            instance.get_export(raw, "run").expect("run is exported").ty
        else {
            panic!("run is not a component function");
        };
        assert!(run.async_(), "the fixture's run is async-lifted");
        validate_component_admission(&engine, &bytes, request)
            .expect("an async-lifted run on the async handler contract is admitted");
    }

    #[test]
    fn event_signature_is_required_only_for_declared_handlers() {
        let engine = build_engine(&[]).unwrap();
        for (name, event) in [
            ("sample:events/track@1.0.0", true),
            ("platform-fixture:widget/record-batch@1.0.0", false),
        ] {
            let bytes = component_bytes_exporting(
                name,
                "",
                "",
                ManglingAndAbi::Legacy(LiftLowerAbi::AsyncCallback),
            );
            let mut request = request();
            let mut operation = request.declaration.operations.remove(OPERATION).unwrap();
            operation.output_ports.clear();
            request
                .declaration
                .operations
                .insert(name.parse().unwrap(), operation);
            let handlers = BTreeSet::from([name.parse().unwrap()]);
            let result = validate_with_handlers(&engine, &bytes, request.clone(), &handlers);
            if event {
                // Deploy reads the event package version from this import.
                let descriptor = result.unwrap();
                assert!(descriptor.imports.iter().any(|import| {
                    wamn_component_policy::platform_import_row(import)
                        .is_some_and(|row| row.package == "wamn:event")
                }));
                assert!(validate_component_admission(&engine, &bytes, request).is_err());
            } else {
                assert!(result.is_err());
            }
        }
    }

    #[test]
    fn typed_async_operation_requires_owned_values() {
        const TYPED_OPERATION: &str = "platform-fixture:widget/record-batch@1.0.0";
        let engine = build_engine(&[]).expect("engine builds");
        for (input, output, context, refusal, expected) in [
            (
                "list<item>",
                "list<item>",
                "node-context",
                "node-error",
                true,
            ),
            ("item", "item", "node-context", "node-error", true),
            ("string", "list<item>", "node-context", "node-error", false),
            (
                "list<own<handle>>",
                "list<item>",
                "node-context",
                "node-error",
                false,
            ),
            ("list<item>", "list<item>", "string", "node-error", false),
            ("list<item>", "list<item>", "node-context", "string", false),
        ] {
            let fixture = "export record-batch;";
            let mut resolve = Resolve::new();
            resolve
                .push_str(
                    "node.wit",
                    include_str!("../../../wit/wamn-node/package.wit"),
                )
                .unwrap();
            let package = resolve
                .push_str(
                    "typed.wit",
                    &format!(
                        r"
                package platform-fixture:widget@1.0.0;
                interface record-batch {{
                    use wamn:node/types@0.2.0.{{node-context, node-error, emission}};
                    resource handle;
                    record item {{ request-id: string, quantity: string }}
                    run: async func(ctx: {context}, input: {input}) -> result<{output}, {refusal}>;
                }}
                world fixture {{ {fixture} }}
            "
                    ),
                )
                .unwrap();
            let world = resolve.select_world(&[package], Some("fixture")).unwrap();
            let mut module = dummy_module(
                &resolve,
                world,
                ManglingAndAbi::Legacy(LiftLowerAbi::AsyncCallback),
            );
            embed_component_metadata(&mut module, &resolve, world, StringEncoding::UTF8).unwrap();
            let bytes = ComponentEncoder::default()
                .module(&module)
                .unwrap()
                .validate(true)
                .encode()
                .unwrap();
            let mut request = request();
            let declaration = request.declaration.operations.remove(OPERATION).unwrap();
            request
                .declaration
                .operations
                .insert(TYPED_OPERATION.parse().unwrap(), declaration);
            let result = validate_component_admission(&engine, &bytes, request);
            if expected {
                result.expect("owned typed values are admitted");
            } else {
                let error = result.unwrap_err();
                assert!(error.to_string().contains("does not match"), "{error}");
            }
        }
    }

    /// Wasmtime 48 adds fixed-length lists. The production engine leaves the
    /// proposal off and refuses such a component as invalid bytes, so this
    /// judges the type from an engine that turns it on.
    #[test]
    fn a_fixed_length_list_of_resources_is_not_an_owned_value() {
        let mut resolve = Resolve::new();
        let package = resolve
            .push_str(
                "fixed.wit",
                r"
                package platform-fixture:fixed@1.0.0;
                interface batch {
                    resource handle;
                    record item { quantity: string }
                    owned: func(input: list<item, 2>);
                    handles: func(input: list<own<handle>, 2>);
                }
                world fixture { export batch; }
            ",
            )
            .unwrap();
        let world = resolve.select_world(&[package], Some("fixture")).unwrap();
        let mut module = dummy_module(&resolve, world, ManglingAndAbi::Standard32);
        embed_component_metadata(&mut module, &resolve, world, StringEncoding::UTF8).unwrap();
        let bytes = ComponentEncoder::default()
            .module(&module)
            .unwrap()
            .validate(true)
            .encode()
            .unwrap();
        let mut config = wash_runtime::wasmtime::Config::new();
        config.wasm_component_model_fixed_length_lists(true);
        let engine = wash_runtime::wasmtime::Engine::new(&config).unwrap();
        let component = Component::new(&engine, &bytes).unwrap();
        let ComponentItem::ComponentInstance(batch) = component
            .component_type()
            .get_export(&engine, "platform-fixture:fixed/batch@1.0.0")
            .expect("the batch interface is exported")
            .ty
        else {
            panic!("the batch export is not an interface instance");
        };
        let input = |name| {
            let ComponentItem::ComponentFunc(func) = batch
                .get_export(&engine, name)
                .expect("function is exported")
                .ty
            else {
                panic!("{name} is not a component function");
            };
            func.params().next().expect("one input").1
        };
        let owned = input("owned");
        assert!(matches!(
            owned,
            wash_runtime::wasmtime::component::Type::FixedLengthList(_)
        ));
        assert!(owned_operation_value(&owned));
        assert!(!owned_operation_value(&input("handles")));
    }

    // No test builds the refused shape -- an async lift of the sync-typed
    // handler.run -- because no tool will: the component model permits the
    // `async` canonical option only on an `async func` type (wasmparser's
    // check_asyncness refused blob-put's first attempt at virtualization), and
    // wit-component's dummy builder simply lifts a sync-typed function
    // synchronously whatever ABI it is asked for. Admission's own refusal of
    // run.async_() on `handler` stands as defence in depth behind the
    // validator, unreachable by any component that validates.

    #[test]
    fn actual_unadmitted_component_import_refuses() {
        let engine = build_engine(&[]).expect("engine builds");
        let bytes = component_bytes("import wasi:sockets/tcp@0.2.3;");

        let error = validate_component_admission(&engine, &bytes, request())
            .expect_err("socket import must refuse");
        assert!(error.source.is::<ProjectImportError>(), "{error}");
        assert!(
            error.to_string().contains("wasi:sockets/tcp@0.2.3"),
            "{error}"
        );
    }

    #[test]
    fn a_pinned_base_is_admitted_when_it_is_embedded() {
        let engine = build_engine(&[]).expect("engine builds");
        let base = base_bytes();
        let bytes = composed(&component_bytes(""), &base);

        let component = validate_component_admission(&engine, &bytes, request_pinning(&base))
            .expect("a composed pinned base admits");

        assert_eq!(component.imports, [NODE_TYPES_IMPORT.to_string()]);
        assert!(component.effects.is_empty());

        // A composed component re-exports its base. That export is admitted
        // only while the base that exports it is embedded.
        let reexporting =
            component_bytes_with_exports("", &format!("export {DEPENDENCY_OPERATION};"));
        validate_component_admission(
            &engine,
            &composed(&reexporting, &base),
            request_pinning(&base),
        )
        .expect("an export of an embedded base admits");
        let error = validate_component_admission(&engine, &reexporting, request_pinning(&base))
            .expect_err("an export of no embedded member refuses");
        assert!(error.to_string().contains(DEPENDENCY_OPERATION), "{error}");

        // A package can pin a base that its workflow graphs name without composing it.
        validate_component_admission(&engine, &component_bytes(""), request_pinning(&base))
            .expect("a pinned base that is not composed admits");
    }

    #[test]
    fn admission_records_only_the_pinned_bases_that_are_embedded() {
        let engine = build_engine(&[]).expect("engine builds");
        let base = base_bytes();
        let absent = wamn_digest::bytes_sha256(b"a pinned base that is not embedded");
        let mut request = request_pinning(&base);
        request.base_digests.insert(absent);
        // A composition also contains the application's own part, which no package pins.
        let own_part = component_bytes("");
        let bytes = composed(&composed(&component_bytes(""), &base), &own_part);

        let component = validate_component_admission(&engine, &bytes, request)
            .expect("a composed pinned base admits");

        assert_eq!(
            component.embedded_bases,
            BTreeSet::from([wamn_digest::bytes_sha256(&base)])
        );
    }

    // The engine parses a second handler export only with this feature enabled.
    // The host and executor enable it in their Cargo manifests.
    // Run this test with `--all-features`.
    #[cfg(feature = "wasm_component_model_implements")]
    #[test]
    fn multi_export_admission_requires_global_union_and_preserves_attachment() {
        let engine = build_engine(&[]).expect("engine builds");
        let base = base_bytes();
        let bytes = composed(
            &component_bytes_with_exports("", "export second: wamn:node/handler@0.2.0;"),
            &base,
        );
        let mut request = request_pinning(&base);
        let second = request
            .declaration
            .operations
            .get(OPERATION)
            .expect("fixture operation exists")
            .clone();
        request
            .declaration
            .operations
            .insert("second".parse().unwrap(), second);

        let component = validate_component_admission(&engine, &bytes, request)
            .expect("both exports of a composition admit");

        assert!(component.operations.contains_key(OPERATION));
        assert!(component.operations.contains_key("second"));
    }

    #[test]
    fn an_unpinned_base_and_an_app_import_refuse() {
        let engine = build_engine(&[]).expect("engine builds");
        let base = base_bytes();

        let unpinned = validate_component_admission(
            &engine,
            &composed(&component_bytes(""), &base),
            request(),
        )
        .expect_err("a composed base that the manifest does not pin refuses");
        assert!(
            unpinned
                .to_string()
                .contains("composed bases are not pinned"),
            "{unpinned}"
        );

        let mut other = request();
        other.base_digests = BTreeSet::from([(format!("sha256:{}", "c".repeat(64)))
            .parse::<wamn_digest::Digest>()
            .unwrap()]);
        let other =
            validate_component_admission(&engine, &composed(&component_bytes(""), &base), other)
                .expect_err("a base embedded under another digest than the pin refuses");
        assert!(
            other.to_string().contains("composed bases are not pinned"),
            "{other}"
        );

        let imported = validate_component_admission(
            &engine,
            &composed(
                &component_bytes(&format!("import {DEPENDENCY_OPERATION};")),
                &base,
            ),
            request_pinning(&base),
        )
        .expect_err("a base operation left as an import refuses");
        assert!(
            imported
                .to_string()
                .contains("declared operation dependencies differ"),
            "{imported}"
        );
    }

    /// The three classes in one import list: an authority-free WASI package, the
    /// router's own invocation seam, and two real effect packages. Only the
    /// last two are recorded, grouped by package with their exact interfaces.
    #[test]
    fn effects_record_only_the_imports_that_leave_the_host() {
        let engine = build_engine(&[]).expect("engine builds");
        let imports = [
            "wasi:clocks/monotonic-clock@0.2.12",
            "wamn:node/types@0.2.0",
            "wamn:postgres/statements@0.4.0",
            "wamn:connection/http@0.1.0",
        ];
        let world_imports = imports.map(|import| format!("import {import};")).join(" ");
        let bytes = component_bytes(&world_imports);
        let mut request = request();
        request.admitted_platform_packages = BTreeSet::from([
            "wamn:node".to_string(),
            "wamn:postgres".to_string(),
            "wamn:connection".to_string(),
        ]);
        let connections = vec![wamn_package::ComponentConnection {
            store_alias: "erp"
                .parse::<wamn_package::canonical_name::CanonicalName>()
                .unwrap()
                .into(),
            requirement_type: wamn_package::ComponentConnectionType::Http,
            mode: wamn_package::ConnectionMode::Write,
        }];
        request.declaration.connections.clone_from(&connections);

        let facts = validate_component_admission(&engine, &bytes, request)
            .expect("an effectful component with a declared connection admits");

        assert_eq!(
            facts.effects,
            vec![
                AdmittedComponentEffect {
                    package: "wamn:connection".parse().unwrap(),
                    interfaces: vec!["wamn:connection/http@0.1.0".to_string()],
                },
                AdmittedComponentEffect {
                    package: "wamn:postgres".parse().unwrap(),
                    interfaces: vec!["wamn:postgres/statements@0.4.0".to_string()],
                },
            ]
        );
        assert_eq!(
            facts
                .imports
                .iter()
                .map(String::as_str)
                .collect::<BTreeSet<_>>(),
            BTreeSet::from(imports)
        );
        assert_eq!(facts.connections, connections);
    }

    /// The negative control. A composed dependency adds no effect of its own:
    /// its base's imports are the composed component's own imports, so an
    /// ambient import and an effect-free base keep the effect-free case path.
    #[test]
    fn a_composed_dependency_takes_its_effects_from_the_composed_imports() {
        let engine = build_engine(&[]).expect("engine builds");
        let base = base_bytes();
        let bytes = composed(
            &component_bytes("import wasi:clocks/monotonic-clock@0.2.12;"),
            &base,
        );
        let component = validate_component_admission(&engine, &bytes, request_pinning(&base))
            .expect("a composition over an effect-free base admits");

        assert!(
            component.effects.is_empty(),
            "an effect-free composition must keep the effect-free case path: {:?}",
            component.effects
        );
    }

    /// Connection authority the environment could never bind is refused at
    /// admission, not discovered when a delivery reaches the effect.
    #[test]
    fn connection_authority_without_a_declared_alias_refuses() {
        let engine = build_engine(&[]).expect("engine builds");
        let bytes = component_bytes("import wamn:connection/http@0.1.0;");
        let mut request = request();
        request.admitted_platform_packages = BTreeSet::from(["wamn:connection".to_string()]);

        let error = validate_component_admission(&engine, &bytes, request)
            .expect_err("undeclared connection authority must refuse");
        assert!(
            error.to_string().contains("no store-alias declares it"),
            "{error}"
        );
    }
}
