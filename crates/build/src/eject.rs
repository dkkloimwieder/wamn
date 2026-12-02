//! Copy generated defaults into application-owned source.
use anyhow::{Context as _, Result};
use quote::quote;
use std::{fs, io::Write as _, path::Path};
use syn::{Item, spanned::Spanned as _};
use wamn_build_output::COMPILED_MANIFEST_NAME;

/// Replace an empty action implementation with its current generated default.
/// The operation's types, SQL and validation continue to come from the compiler.
pub fn action(package: &Path, local: &str) -> Result<std::path::PathBuf> {
    let (model, action) = local.split_once('.').context("use model.action")?;
    let output = wamn_build_output::output_root(package);
    let manifest = wamn_component_policy::PackageManifest::from_slice(&fs::read(
        output.join(COMPILED_MANIFEST_NAME),
    )?)?;
    let declaration = manifest
        .models
        .get(model)
        .context("model is not declared")?;
    let operation = declaration
        .operations
        .iter()
        .find(|(operation, _)| operation.as_str() == action)
        .map(|(_, declaration)| declaration)
        .context("model action is not declared")?;
    let component = operation
        .component
        .as_ref()
        .or_else(|| {
            (manifest.components.len() == 1)
                .then(|| manifest.components.keys().next())
                .flatten()
        })
        .context("action has no component owner")?;
    let workspace = wamn_build_output::package_workspace(package);
    let metadata = cargo_metadata::MetadataCommand::new()
        .manifest_path(workspace.join("Cargo.toml"))
        .no_deps()
        .exec()?;
    let component = metadata
        .packages
        .iter()
        .find(|candidate| candidate.name.as_str() == component.as_str().replace('_', "-"))
        .context("component has no Cargo package")?;
    let source = component
        .targets
        .iter()
        .find(|target| target.is_cdylib())
        .context("component has no library")?
        .src_path
        .as_std_path();
    let original = fs::read_to_string(source)?;
    let syntax = syn::parse_file(&original)?;
    let implementation = syntax
        .items
        .iter()
        .find_map(|item| {
            let Item::Impl(implementation) = item else {
                return None;
            };
            let (path, _) = implementation.trait_.as_ref()?;
            let path = path
                .segments
                .iter()
                .map(|segment| segment.ident.to_string())
                .collect::<Vec<_>>();
            (path == ["generated", model, action, "Action"] && implementation.items.is_empty())
                .then_some(implementation)
        })
        .context("action needs an empty generated Action implementation")?;
    let generated = syn::parse_file(&fs::read_to_string(
        output.join("component").join(format!("{model}.rs")),
    )?)?;
    let default = generated
        .items
        .into_iter()
        .find_map(|item| {
            let Item::Mod(module) = item else { return None };
            (module.ident == action).then_some(module)
        })
        .context("compiled action is absent")?;
    let mut function = default
        .content
        .context("compiled action has no body")?
        .1
        .into_iter()
        .find_map(|item| match item {
            Item::Fn(function) if function.sig.ident == "default_handle" => Some(function),
            _ => None,
        })
        .context("compiled action has no default implementation")?;
    function.vis = syn::Visibility::Inherited;
    function.sig.ident = syn::Ident::new("run", function.sig.ident.span());
    let module = syn::Ident::new(&format!("{model}_{action}"), function.sig.ident.span());
    let model_id = syn::Ident::new(model, function.sig.ident.span());
    let action_id = syn::Ident::new(action, function.sig.ident.span());
    let namespace = syn::Ident::new(manifest.package.id.as_str(), function.sig.ident.span());
    let owned = quote! {
        #[allow(unused_imports)]
        use {
            crate::data::generated::#model_id as model,
            crate::data::generated::error::Error,
            crate::generated::#model_id::#action_id::codec,
            crate::exports::#namespace::#model_id::#action_id as contract,
            wamn_guest::postgres_statements::{Connection, Transaction},
        };
        impl crate::generated::#model_id::#action_id::Action for crate::Component { #function }
    };
    let span: proc_macro2::Span = implementation.span();
    // Syn skips the byte order mark when it assigns spans.
    let span_source = original.strip_prefix('\u{feff}').unwrap_or(&original);
    let prefix_len = original.len() - span_source.len();
    let offset = |line: usize, column: usize| -> Result<usize> {
        let mut lines = span_source.split_inclusive('\n');
        let start = lines.by_ref().take(line - 1).map(str::len).sum::<usize>();
        let line = lines.next().context("action span line is absent")?;
        let column = line
            .char_indices()
            .map(|(byte, _)| byte)
            .chain(std::iter::once(line.len()))
            .nth(column)
            .context("action span column is absent")?;
        Ok(prefix_len + start + column)
    };
    let range = offset(span.start().line, span.start().column)?
        ..offset(span.end().line, span.end().column)?;
    let mut authored = original;
    authored.replace_range(range, &format!("mod {module};"));
    let destination = source.with_file_name(format!("{module}.rs"));
    write_action(&destination, &owned.to_string(), source, &authored)?;
    Ok(destination)
}

fn write_action(destination: &Path, owned: &str, source: &Path, authored: &str) -> Result<()> {
    let directory = destination.parent().context("action directory is absent")?;
    let mut temporary = tempfile::Builder::new();
    temporary.suffix(".rs");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        // Match the usual source file permissions, subject to the process umask.
        temporary.permissions(fs::Permissions::from_mode(0o666));
    }
    let mut file = temporary
        .tempfile_in(directory)
        .with_context(|| format!("create temporary action in {}", directory.display()))?;
    file.write_all(owned.as_bytes())
        .with_context(|| format!("write {}", file.path().display()))?;
    let output = std::process::Command::new("rustfmt")
        .args(["--edition", "2024"])
        .arg(file.path())
        .output()
        .context("run rustfmt on the ejected action")?;
    anyhow::ensure!(
        output.status.success(),
        "format ejected action: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    file.persist_noclobber(destination)
        .map_err(|error| error.error)
        .with_context(|| format!("publish {}", destination.display()))?;

    fs::write(source, authored)
        .with_context(|| format!("write {}", source.display()))
        .map_err(|error| match fs::remove_file(destination) {
            Ok(()) => error,
            Err(removal) => error.context(format!("remove {}: {removal}", destination.display())),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatting_failure_leaves_only_the_original_source() {
        let scratch = tempfile::tempdir().unwrap();
        let source = scratch.path().join("lib.rs");
        let original = b"impl generated::thing::get::Action for Component {}\n";
        fs::write(&source, original).unwrap();
        let destination = scratch.path().join("thing_get.rs");

        assert!(write_action(&destination, "fn", &source, "mod thing_get;").is_err());
        assert!(!destination.try_exists().unwrap());
        assert_eq!(fs::read(&source).unwrap(), original);
        let entries: Vec<_> = fs::read_dir(scratch.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(entries, [source]);
    }

    #[test]
    fn ejected_action_owns_the_default() {
        let scratch = tempfile::tempdir().unwrap();
        let workspace = scratch.path().join("apps");
        let package = workspace.join("package");
        let component_root = package.join("component");
        fs::create_dir_all(component_root.join("src")).unwrap();
        fs::write(
            workspace.join("Cargo.toml"),
            "[workspace]\nmembers = [\"package/component\"]\n",
        )
        .unwrap();
        fs::write(component_root.join("Cargo.toml"), "[package]\nname = \"component\"\nversion = \"1.0.0\"\nedition = \"2024\"\n[lib]\ncrate-type = [\"cdylib\"]\n").unwrap();
        let source = component_root.join("src/lib.rs");
        fs::write(
            &source,
            r"extern crate self as wamn_guest;
            pub use crate as postgres_statements;
            pub struct Connection;
            pub struct Transaction;
            mod data {
                pub mod generated {
                    pub mod thing { pub struct Row; }
                    pub mod error { pub struct Error; }
                }
            }
            mod exports { pub mod package { pub mod thing { pub mod get {
                pub type GetRequest = ();
                pub type GetResult = ();
            }}}}
            mod generated {
                use crate::data::generated as data;
                pub mod thing { pub mod get {
                    pub(crate) mod codec {}
                    pub trait Action {
                        async fn run(request: crate::exports::package::thing::get::GetRequest)
                            -> crate::exports::package::thing::get::GetResult { request }
                    }
                }}
            }
            struct Component;
            impl generated::thing::get::Action for Component {}
            ",
        )
        .unwrap();
        let output = wamn_build_output::output_root(&package);
        fs::create_dir_all(output.join("component")).unwrap();
        fs::write(output.join(COMPILED_MANIFEST_NAME), serde_json::to_vec(&serde_json::json!({
            "package": {"id": "package", "version": "1.0.0"},
            "models": {"thing": {"schema": "data", "table": "thing", "owner": "package", "default_sort": {"field": "id", "direction": "ascending"}, "audit_log": {"columns": [], "retention": "none"}, "operations": {"get": {"permission": "thing.get", "result": "one"}}}},
            "connections": {}, "components": {"component": {}}
        })).unwrap()).unwrap();
        fs::write(output.join("component/thing.rs"), "pub mod get { pub async fn default_handle(request: contract::GetRequest) -> contract::GetResult { let _row = model::Row; let _error: Option<Error> = None; request } }").unwrap();
        action(&package, "thing.get").unwrap();
        let compiled = std::process::Command::new("rustc")
            .args([
                "--edition",
                "2024",
                "--crate-type",
                "lib",
                "--emit",
                "metadata",
            ])
            .arg(&source)
            .arg("-o")
            .arg(scratch.path().join("component.rmeta"))
            .output()
            .unwrap();
        assert!(
            compiled.status.success(),
            "{}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        assert!(action(&package, "thing.get").is_err());
    }
}
