//! Prepare the HTTPS host test from a finished package build.
use anyhow::Context as _;
use serde_json::json;
use std::{collections::BTreeMap, path::Path};
use wamn_env::env::{
    bindings::application_bindings,
    database::{ConnectionBinding, IntegrationBinding},
    document::EnvDocument,
    write::release_values,
};

pub(crate) fn https_values(output: &Path) -> anyhow::Result<()> {
    let package = crate::preflight::published_manifest(output)?;
    let digest = wamn_digest::bytes_sha256(&serde_json::to_vec(&package)?);
    let mut document = EnvDocument::from_json(
        br#"{"org":"acme","project":"shop","env":"dev","target":"cloud","revocation_seconds":0,
        "integrations":{"api":{"version":1}},"apps":{"https":{"connections":{"upstream":"api"}}}}"#,
    )?;
    let (app, selection) = document.apps.iter_mut().next().context("https app")?;
    selection.current = Some(digest);
    selection.packages.insert(package.package.id.clone());
    let integration = IntegrationBinding {
        integration_type: "http".into(),
        runtime: "host".into(),
        schema: None,
        digest: None,
        local_only: false,
        exports: vec!["wamn:connection/http@0.1.0".into()],
        write_interfaces: vec![],
        placement: "cloud".into(),
    };
    let connection = ConnectionBinding {
        id: "905b44e1-5e40-4abb-9218-3c10867bbd03".into(),
        integration_type: "http".into(),
        parameters: json!({"primary-authority":"https://api.example.com/","tls-verification":"verify-authority"}),
        target: "cloud".into(),
        authority: None,
    };
    let bindings = application_bindings(
        [(app, &*selection, vec![&package])],
        &BTreeMap::from([("api", (integration, connection, None))]),
    )?;
    let app = app.clone();
    let values = release_values(
        &document,
        "test",
        &app,
        &BTreeMap::from([(package.package.id.clone(), package)]),
        &digest,
        &bindings,
        "registry.example/integrations",
        "registry.example/components",
    )?;
    std::fs::write(
        output.with_file_name("https-values.json"),
        serde_json::to_vec(&values)?,
    )?;
    Ok(())
}
