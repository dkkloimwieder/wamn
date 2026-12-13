//! Composes an overlay component with its bases into one component.
//!
//! The bases are those the overlay package pins in its manifest's
//! `base_dependencies`. The overlay imports each base operation it calls under
//! the base's own export name, so this tool plugs each overlay import that
//! exactly one base exports. A base the overlay calls nothing of is not a
//! member, and an overlay that calls no base is returned unchanged. Each
//! member is embedded with its bytes unchanged, so publish can hash each
//! embedded component.
//!
//! Each member that imports `wamn:postgres/statements` gets an outer import of
//! its own, named by the member's position in the composition (`sql-0`,
//! `sql-1`). Each import has a separate instance type and carries the same
//! `(implements ..)` interface label. Every import borrows the operation's
//! host transaction. No per-member SQL ownership record is needed.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, bail};
use wac_graph::types::{ItemKind, Package, Types};
use wac_graph::{CompositionGraph, EncodeOptions, NodeId, PackageId};
use wamn_component_policy::STATEMENTS_INTERFACE;
use wasmparser::{Parser, Payload};

/// One registered and instantiated member of the composition.
#[derive(Debug, Clone, Copy)]
struct Member {
    package: PackageId,
    instance: NodeId,
}

/// Composes the overlay and the bases it calls into one component.
pub(crate) fn compose(overlay: Vec<u8>, bases: Vec<Vec<u8>>) -> anyhow::Result<Vec<u8>> {
    let overlay_imports = names(&overlay, "overlay", false)?;
    // Each base export the overlay imports, and the base that exports it.
    let mut plugs = BTreeMap::<String, usize>::new();
    let mut called = BTreeSet::new();
    for (index, base) in bases.iter().enumerate() {
        for export in names(base, &format!("base-{index}"), true)? {
            if !overlay_imports.contains(&export) {
                continue;
            }
            if plugs.insert(export.clone(), index).is_some() {
                bail!("two bases export {export}, which the overlay imports");
            }
            called.insert(index);
        }
    }
    if called.is_empty() {
        return Ok(overlay);
    }

    let mut graph = CompositionGraph::new();
    let mut members = Vec::with_capacity(1 + called.len());

    let overlay = instantiate(&mut graph, "wamn-member:overlay", overlay)?;

    let mut base_members = BTreeMap::new();
    for (index, bytes) in bases.into_iter().enumerate() {
        if !called.contains(&index) {
            continue;
        }
        let member = instantiate(&mut graph, &format!("wamn-member:base-{index}"), bytes)?;
        members.push(member);
        base_members.insert(index, member);
    }

    // Overlay interfaces use base types. An exported interface may only use
    // types that an earlier import or export names, so the overlay exports last.
    members.push(overlay);

    for (export, index) in &plugs {
        let base = base_members[index];
        let argument = graph
            .alias_instance_export(base.instance, export)
            .with_context(|| format!("base-{index} does not export {export}"))?;
        graph
            .set_instantiation_argument(overlay.instance, export, argument)
            .with_context(|| format!("plug {export} into the overlay"))?;
    }

    let statement_instances = name_statement_instances(&mut graph, &members)?;

    for member in members {
        let names = graph.types()[graph[member.package].ty()]
            .exports
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        for name in names {
            let export = graph
                .alias_instance_export(member.instance, &name)
                .with_context(|| format!("alias member export {name}"))?;
            graph
                .export(export, &name)
                .with_context(|| format!("export {name} from the composed component"))?;
        }
    }

    let mut composed = graph
        .encode(EncodeOptions {
            define_components: true,
            validate: true,
            processor: None,
        })
        .context("encode the composed component")?;
    composed = label_statement_imports(&composed, &statement_instances)?;
    Ok(composed)
}

/// The import names, or with `exports` the export names, of one component.
fn names(bytes: &[u8], name: &str, exports: bool) -> anyhow::Result<BTreeSet<String>> {
    let mut types = Types::default();
    let package = Package::from_bytes(name, None, bytes.to_vec(), &mut types)
        .with_context(|| format!("read member component {name}"))?;
    let world = &types[package.ty()];
    let names = if exports {
        world.exports.keys()
    } else {
        world.imports.keys()
    };
    Ok(names.cloned().collect())
}

/// Give each member that imports the statements interface an outer import of
/// its own, named by its position.
fn name_statement_instances(
    graph: &mut CompositionGraph,
    members: &[Member],
) -> anyhow::Result<BTreeSet<String>> {
    let mut instances = BTreeSet::new();
    for (position, member) in members.iter().enumerate() {
        if !graph.types()[graph[member.package].ty()]
            .imports
            .contains_key(STATEMENTS_INTERFACE)
        {
            continue;
        }
        let name = format!("sql-{position}");
        statement_import(graph, *member, &name, STATEMENTS_INTERFACE)?;
        instances.insert(name);
    }
    Ok(instances)
}

fn statement_import(
    graph: &mut CompositionGraph,
    member: Member,
    name: &str,
    argument: &str,
) -> anyhow::Result<()> {
    let ItemKind::Instance(interface) = graph.types()[graph[member.package].ty()].imports[argument]
    else {
        bail!("statements import is not an instance");
    };
    // Anonymous interfaces keep the graph aggregator from merging these
    // resource owners. Restore their implements labels after encoding.
    let mut interface = graph.types()[interface].clone();
    interface.id = None;
    let type_ = ItemKind::Instance(graph.types_mut().add_interface(interface));
    let import = graph.import(name, type_)?;
    graph.set_instantiation_argument(member.instance, argument, import)?;
    Ok(())
}

fn label_statement_imports(bytes: &[u8], instances: &BTreeSet<String>) -> anyhow::Result<Vec<u8>> {
    use wasm_encoder::reencode::{ReencodeComponent as _, RoundtripReencoder};
    use wasm_encoder::{Component, ComponentExternName, ComponentImportSection, RawSection};

    let mut output = Component::new();
    let mut depth = 0_usize;
    for payload in Parser::new(0).parse_all(bytes) {
        let payload = payload?;
        if depth == 0 {
            if let Payload::ComponentImportSection(imports) = payload {
                let mut section = ComponentImportSection::new();
                for import in imports {
                    let import = import?;
                    let mut name = ComponentExternName::from(import.name.name);
                    name.external_id = import.name.external_id.map(Into::into);
                    name.version_suffix = import.name.version_suffix.map(Into::into);
                    name.implements = if instances.contains(import.name.name) {
                        Some(STATEMENTS_INTERFACE.into())
                    } else {
                        import.name.implements.map(Into::into)
                    };
                    section.import(name, RoundtripReencoder.component_type_ref(import.ty)?);
                }
                output.section(&section);
                continue;
            }
            if let Some((id, range)) = payload.as_section() {
                let range = usize::try_from(range.start)?..usize::try_from(range.end)?;
                output.section(&RawSection {
                    id,
                    data: &bytes[range],
                });
            }
        }
        match payload {
            Payload::ModuleSection { .. } | Payload::ComponentSection { .. } => depth += 1,
            Payload::End(_) => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    Ok(output.finish())
}

fn instantiate(graph: &mut CompositionGraph, name: &str, bytes: Vec<u8>) -> anyhow::Result<Member> {
    let package = Package::from_bytes(name, None, bytes, graph.types_mut())
        .with_context(|| format!("read member component {name}"))?;
    let package = graph
        .register_package(package)
        .with_context(|| format!("register member component {name}"))?;
    let instance = graph.instantiate(package);
    Ok(Member { package, instance })
}

#[cfg(test)]
mod app_composition;

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use wac_graph::types::{Package, Types};

    use super::compose;
    use wamn_component_policy::validate_app_member;

    const HTTP_HANDLER: &str = "wasi:http/handler@0.3.0";
    const HOST_LOG: &str =
        r#"(import "test:host/log@1.0.0" (instance (export "log" (func (param "x" u32)))))"#;

    fn component(imports: &str, export: &str) -> Vec<u8> {
        wat::parse_str(format!(
            r#"(component
                {imports}
                (core module $m (func (export "run") (param i32) (result i32) local.get 0))
                (core instance $i (instantiate $m))
                (func $run (param "x" u32) (result u32) (canon lift (core func $i "run")))
                (instance $out (export "run" (func $run)))
                (export "{export}" (instance $out))
            )"#
        ))
        .expect("the test component text is valid")
    }

    fn operation_import(name: &str) -> String {
        format!(
            r#"(import "{name}" (instance (export "run" (func (param "x" u32) (result u32)))))"#
        )
    }

    fn overlay() -> Vec<u8> {
        component(
            &format!("{HOST_LOG}{}", operation_import("test:base/op@1.0.0")),
            "test:overlay/main@1.0.0",
        )
    }

    fn base() -> Vec<u8> {
        component(HOST_LOG, "test:base/op@1.0.0")
    }

    #[test]
    fn composition_plugs_operations_by_export_name() {
        let entry = overlay();
        let member = base();
        let mut input_types = Types::default();
        let mut expected_exports = BTreeSet::new();
        let mut expected_imports = BTreeSet::new();
        for (name, bytes) in [("entry", &entry), ("member", &member)] {
            let package =
                Package::from_bytes(name, None, bytes.as_slice(), &mut input_types).unwrap();
            let world = &input_types[package.ty()];
            expected_exports.extend(world.exports.keys().cloned());
            expected_imports.extend(world.imports.keys().cloned());
        }
        expected_imports.retain(|name| !expected_exports.contains(name));
        let composed = compose(entry, vec![member]).expect("the members compose");
        let mut types = Types::default();
        let package = Package::from_bytes("composed", None, composed, &mut types)
            .expect("the composed bytes are a component");
        let world = &types[package.ty()];
        assert_eq!(
            world.imports.keys().cloned().collect::<BTreeSet<_>>(),
            expected_imports,
            "only the import no member satisfies stays an import"
        );
        assert_eq!(
            world.exports.keys().cloned().collect::<BTreeSet<_>>(),
            expected_exports,
            "every member export is a composed export"
        );
    }

    #[test]
    fn composition_keeps_statement_imports_separate_per_member() {
        use wamn_component_policy::STATEMENTS_INTERFACE;
        use wasmtime::component::{Component, types::ComponentItem};

        let statements = format!(
            r#"(import "{STATEMENTS_INTERFACE}" (instance (export "transaction" (type (sub resource)))))"#
        );
        let operation = "test:base/op@1.0.0";
        let base = component(&statements, operation);
        let overlay = component(
            &format!("{statements}{}", operation_import(operation)),
            "test:overlay/main@1.0.0",
        );
        let composed = compose(overlay, vec![base]).expect("compose both SQL users");
        let mut config = wasmtime::Config::new();
        config.wasm_component_model_implements(true);
        let engine = wasmtime::Engine::new(&config).unwrap();
        let component = Component::new(&engine, composed).unwrap();
        let world = component.component_type();
        let transaction = |name| {
            let import = world.get_import(&engine, name).unwrap();
            assert_eq!(import.implements, Some(STATEMENTS_INTERFACE));
            let ComponentItem::ComponentInstance(instance) = import.ty else {
                panic!("{name} must import an instance");
            };
            let export = instance.get_export(&engine, "transaction").unwrap();
            let ComponentItem::Resource(resource) = export.ty else {
                panic!("{name} must export a transaction resource");
            };
            resource
        };
        assert_ne!(transaction("sql-0"), transaction("sql-1"));
    }

    /// A pinned base that the overlay calls nothing of is no member, and an
    /// overlay that calls no base is returned unchanged.
    #[test]
    fn an_overlay_that_calls_no_base_is_returned_unchanged() {
        let overlay = component(HOST_LOG, "test:overlay/main@1.0.0");
        let composed = compose(overlay, vec![base()]).expect("the overlay composes");
        let mut types = Types::default();
        let package = Package::from_bytes("test:result", None, composed, &mut types)
            .expect("inspect the component");
        assert!(
            types[package.ty()]
                .exports
                .contains_key("test:overlay/main@1.0.0")
        );
        assert!(
            !types[package.ty()]
                .exports
                .contains_key("test:base/op@1.0.0")
        );
    }

    /// Two bases that both export an operation the overlay imports leave the
    /// link ambiguous, so the composition refuses.
    #[test]
    fn two_bases_exporting_one_imported_operation_refuse() {
        assert!(compose(overlay(), vec![base(), base()]).is_err());
    }

    #[test]
    fn app_members_cannot_import_operation_authority_or_export_http() {
        let imports = [
            r#"(import "wamn:operation/operation@0.1.0" (instance))"#,
            r#"(import "entry" (implements "wamn:operation/operation@0.1.0") (instance))"#,
            r#"(import "wamn:operation/other@2.0.0" (instance))"#,
            r#"(import "entry" (implements "wamn:operation/other@2.0.0") (instance))"#,
            r#"(import "wamn:operation/other" (instance))"#,
        ];
        for import in imports {
            let member = component(import, "test:base/op@1.0.0");
            assert!(validate_app_member(&member).is_err());
            let wrapped = compose(
                component(
                    &operation_import("test:base/op@1.0.0"),
                    "test:overlay/main@1.0.0",
                ),
                vec![member],
            )
            .expect("the ordinary composer can wrap the forbidden member");
            assert!(validate_app_member(&wrapped).is_err());
        }
        for interface in [
            "wamn:postgres/statements@0.4.0",
            "wamn:operations/operation@0.1.0",
            "other:operation/operation@0.1.0",
        ] {
            let member = component(&operation_import(interface), "test:base/op@1.0.0");
            validate_app_member(&member).expect("a different package is not entry authority");
        }
        let member = component("", HTTP_HANDLER);
        assert!(validate_app_member(&member).is_err());
        let hidden = wat::parse_str(format!(
            r#"(component (component (instance $handler)
                (export "{HTTP_HANDLER}" (instance $handler))))"#
        ))
        .expect("encode a hidden nested handler");
        assert!(validate_app_member(&hidden).is_err());
    }
}
