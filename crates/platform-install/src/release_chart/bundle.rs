//! Select and assemble the published chart bundle.

use std::{
    fs::File,
    io::{self, Write as _},
    path::{Path, PathBuf},
};

use anyhow::{Context as _, ensure};
use serde_json::Value;

use super::{PodRegistry, oci_chart_digest, pod_registry_reference, registry_uses_http};
use crate::platform_registry::require_image_digest;

/// A prepared platform chart validated before provider setup.
#[derive(Debug)]
pub struct SelectedChart {
    directory: PathBuf,
    _download: Option<tempfile::TempDir>,
    /// The version declared by the selected release chart.
    pub version: String,
    values: Value,
    host: String,
    digest: Option<wamn_digest::Digest>,
}

impl SelectedChart {
    /// Return the digest when the chart was pulled by OCI reference.
    pub fn digest(&self) -> Option<wamn_digest::Digest> {
        self.digest
    }

    /// Borrow the parsed chart defaults.
    pub fn values(&self) -> &Value {
        &self.values
    }

    /// Borrow the canonical chart directory.
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// Borrow the host, a top-level platform image, or a role image by name.
    ///
    /// # Errors
    /// Returns an error if the named image is absent or unselected.
    pub fn image(&self, name: &str) -> anyhow::Result<&str> {
        if name == "host" {
            return Ok(&self.host);
        }
        let platform = &self.values["platform"];
        platform
            .get(name)
            .or_else(|| platform["roles"].get(name))
            .and_then(|entry| entry["image"].as_str())
            .filter(|image| !image.is_empty())
            .with_context(|| {
                format!(
                    "selected chart {} has no {name} image",
                    self.directory.display()
                )
            })
    }
}

/// Read a local chart or pull a complete prepared chart with Helm.
///
/// # Errors
/// Returns an error for missing payload files, invalid metadata, or unpinned images.
pub async fn select(
    chart: &Path,
    registry_auth_file: Option<&Path>,
    oci_ca_paths: &[PathBuf],
    pod_registry: Option<&PodRegistry>,
) -> anyhow::Result<SelectedChart> {
    let reference = chart.to_str().context("chart reference must be UTF-8")?;
    let digest = reference
        .starts_with("oci://")
        .then(|| oci_chart_digest(reference))
        .transpose()?;
    let download = if let Some(oci_reference) = reference.strip_prefix("oci://") {
        let directory = tempfile::tempdir()?;
        oci_reference.split_once('/').context("chart repository")?;
        let pull_reference = pod_registry_reference(reference, pod_registry);
        let plain_http = registry_uses_http(&pull_reference, pod_registry);
        let mut ca_file = None;
        if !plain_http && !oci_ca_paths.is_empty() {
            // Helm accepts one file. Copy each configured PEM bundle into it.
            let mut bundle = tempfile::NamedTempFile::new_in(directory.path())
                .context("create the chart registry CA bundle")?;
            for path in oci_ca_paths {
                let mut source = File::open(path)
                    .with_context(|| format!("open registry CA file {}", path.display()))?;
                io::copy(&mut source, &mut bundle)
                    .with_context(|| format!("copy registry CA file {}", path.display()))?;
                bundle
                    .write_all(b"\n")
                    .context("write the chart registry CA bundle")?;
            }
            ca_file = Some(bundle);
        }
        wamn_kubernetes::helm::pull_chart(
            &pull_reference,
            directory.path(),
            plain_http,
            registry_auth_file,
            ca_file.as_ref().map(tempfile::NamedTempFile::path),
        )
        .await?;
        Some(directory)
    } else {
        None
    };
    let directory = if let Some(download) = &download {
        let entries = std::fs::read_dir(download.path()).context("read pulled chart archive")?;
        let mut chart_directory = None;
        for entry in entries {
            let path = entry.context("read pulled chart archive entry")?.path();
            if path.join("Chart.yaml").is_file() {
                ensure!(
                    chart_directory.is_none(),
                    "pulled archive holds several charts"
                );
                chart_directory = Some(path);
            }
        }
        chart_directory.context("pulled archive holds no chart")?
    } else {
        chart
            .canonicalize()
            .with_context(|| format!("resolve selected chart {}", chart.display()))?
    };
    let metadata = read_yaml(&directory.join("Chart.yaml"))?;
    let version = require_chart_version(&metadata, "app")?.to_owned();
    let platform = directory.join("platform");
    for name in ["infra", "org"] {
        require_file(&platform.join(name).join("Chart.yaml"))?;
    }
    for (leaf, name) in [
        ("app", "app"),
        ("env", "wamn-env"),
        ("env-boundary", "wamn-env-boundary"),
        ("platform", "wamn-platform"),
        ("project", "wamn-project"),
    ] {
        let metadata = read_yaml(&platform.join(leaf).join("Chart.yaml"))?;
        require_chart_version(&metadata, name)?;
    }
    let logs = platform.join("logs");
    let metadata = read_yaml(&logs.join("Chart.yaml"))?;
    require_chart_version(&metadata, crate::install::LOGS)?;
    let files = logs.join("files");
    for input in ["sources", "retention", "fluent-bit.conf"] {
        require_file(&files.join(input))?;
    }
    let config = std::fs::read_to_string(files.join("fluent-bit.conf"))?;
    for line in config.lines() {
        let mut fields = line.split_whitespace();
        if let Some(key) = fields.next()
            && ["@include", "parsers_file", "script"]
                .iter()
                .any(|k| key.eq_ignore_ascii_case(k))
        {
            let path = fields.next().context("missing Fluent Bit file reference")?;
            let name = Path::new(path)
                .file_name()
                .context("invalid Fluent Bit file reference")?;
            require_file(&files.join(name))?;
        }
    }
    let lock = read_yaml(&logs.join("Chart.lock"))?;
    let dependency = &lock["dependencies"][0];
    ensure!(
        dependency["name"] == "fluent-bit" && metadata["dependencies"] == lock["dependencies"],
        "missing or inconsistent fluent-bit dependency"
    );
    let fluent_version = dependency["version"]
        .as_str()
        .context("missing fluent-bit version")?;
    require_file(&logs.join(format!("charts/fluent-bit-{fluent_version}.tgz")))?;
    let defaults = read_yaml(&logs.join("values.yaml"))?;
    let image = &defaults["fluent-bit"]["image"];
    let repository = image["repository"]
        .as_str()
        .context("missing Fluent Bit repository")?;
    ensure!(
        image["tag"] == "-" && image["digest"].is_null(),
        "use the digest in the Fluent Bit repository reference"
    );
    require_image_digest(repository).context("invalid Fluent Bit image")?;
    let values = read_yaml(&directory.join("values.yaml"))?;
    let host = values["platform"]["host"]["image"]
        .as_str()
        .context("host has no image")?
        .to_owned();
    require_image_digest(&host).context("invalid selected host image")?;
    validate_platform_images(&values["platform"]).context("invalid selected platform image")?;
    for name in ["roles/ingress", "workflow"] {
        ensure!(
            values
                .pointer(&format!("/platform/{name}/image"))
                .and_then(Value::as_str)
                .is_some_and(|image| !image.is_empty()),
            "selected chart {} has no {name} image",
            directory.display()
        );
    }
    Ok(SelectedChart {
        directory,
        _download: download,
        version,
        values,
        host,
        digest,
    })
}

fn require_chart_version<'a>(metadata: &'a Value, name: &str) -> anyhow::Result<&'a str> {
    ensure!(metadata["name"] == name, "expected chart {name}");
    metadata["version"]
        .as_str()
        .filter(|version| !version.trim().is_empty())
        .with_context(|| format!("chart {name} has no version"))
}

fn read_yaml(file: &Path) -> anyhow::Result<Value> {
    serde_saphyr::from_slice_with_options(
        &std::fs::read(file).with_context(|| format!("read {}", file.display()))?,
        serde_saphyr::options! { with_snippet: false },
    )
    .map_err(|_| anyhow::anyhow!("decode {}", file.display()))
}

fn require_file(file: &Path) -> anyhow::Result<()> {
    let metadata = std::fs::metadata(file)
        .with_context(|| format!("read prepared payload {}", file.display()))?;
    ensure!(
        metadata.is_file() && metadata.len() > 0,
        "missing or empty prepared payload {}",
        file.display()
    );
    Ok(())
}

fn validate_platform_images(value: &Value) -> anyhow::Result<()> {
    match value {
        Value::Object(fields) => {
            for (name, value) in fields {
                if name == "image" {
                    if !value.is_null() && value != "" {
                        require_image_digest(value.as_str().context("image must be a string")?)?;
                    }
                } else {
                    validate_platform_images(value)?;
                }
            }
        }
        Value::Array(entries) => {
            for entry in entries {
                validate_platform_images(entry)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Package all charts beside the stamped release. Workers fetch this complete archive.
pub fn prepare_payload(repository: &Path, chart: &Path) -> anyhow::Result<()> {
    let platform = chart.join("platform");
    std::fs::create_dir_all(&platform)?;
    // Helm stores every chart file in the release record, including unrendered assets.
    // Install the stamped application chart from this leaf to keep the bundle out of that record.
    let app = platform.join("app");
    std::fs::create_dir(&app)?;
    for name in ["Chart.yaml", "values.yaml"] {
        std::fs::copy(chart.join(name), app.join(name))?;
    }
    copy_package_output(&chart.join("templates"), &app.join("templates"))?;
    for (name, source) in [
        ("infra", "deploy/charts/infrastructure"),
        ("platform", "deploy/charts/platform"),
        ("logs", "deploy/charts/logs"),
        ("org", "deploy/charts/org"),
        ("env", "deploy/charts/env"),
        ("env-boundary", "deploy/charts/env-boundary"),
        ("project", "deploy/charts/project"),
    ] {
        copy_package_output(&repository.join(source), &platform.join(name))?;
    }
    Ok(())
}

fn copy_package_output(from: &Path, to: &Path) -> anyhow::Result<()> {
    std::fs::create_dir(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        let destination = to.join(entry.file_name());
        if file_type.is_dir() {
            copy_package_output(&path, &destination)?;
        } else {
            // Package the shared chart inputs as files so each chart runs on its own.
            let shared = [
                (
                    "deploy/charts/platform/logs-values.yaml",
                    "../logs/values.yaml",
                ),
                (
                    "deploy/charts/platform/postgres-image",
                    "../infrastructure/postgres-image",
                ),
                (
                    "deploy/charts/platform/templates/_system-database.tpl",
                    "../../infrastructure/templates/_system-database.tpl",
                ),
            ];
            ensure!(
                file_type.is_file()
                    || (file_type.is_symlink()
                        && shared.iter().any(|(source, target)| {
                            path.ends_with(source)
                                && path.read_link().is_ok_and(|link| link == Path::new(target))
                        })),
                "package output must contain regular files"
            );
            std::fs::copy(path, destination)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    use crate::release_chart::test_util::prepared_chart as prepare_fixture;

    fn prepared_chart() -> TempDir {
        let repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        prepare_fixture(&repository).unwrap()
    }

    fn write_values(chart: &TempDir, values: &Value) {
        std::fs::write(
            chart.path().join("values.yaml"),
            serde_saphyr::to_string(values).unwrap(),
        )
        .unwrap();
    }

    fn image_pointers(value: &Value, path: &str, pointers: &mut Vec<String>) {
        match value {
            Value::Object(fields) => {
                for (key, value) in fields {
                    let path = format!("{path}/{key}");
                    if key == "image" && value.as_str().is_some_and(|image| !image.is_empty()) {
                        pointers.push(path);
                    } else {
                        image_pointers(value, &path, pointers);
                    }
                }
            }
            Value::Array(entries) => {
                for (index, value) in entries.iter().enumerate() {
                    image_pointers(value, &format!("{path}/{index}"), pointers);
                }
            }
            _ => {}
        }
    }

    #[tokio::test]
    async fn selection_requires_each_collector_setting() -> anyhow::Result<()> {
        let chart = prepared_chart();
        let files = chart.path().join("platform/logs/files");
        select(chart.path(), None, &[], None).await?;
        for entry in std::fs::read_dir(files)? {
            let path = entry?.path();
            let saved = std::fs::read(&path)?;
            std::fs::remove_file(&path)?;
            assert!(
                select(chart.path(), None, &[], None).await.is_err(),
                "{}",
                path.display()
            );
            std::fs::write(path, saved)?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn selection_accepts_independent_registries_and_tags() {
        let chart = prepared_chart();
        let selected = select(&chart.path().join("platform/.."), None, &[], None)
            .await
            .unwrap();
        assert_eq!(selected.directory(), chart.path().canonicalize().unwrap());
        assert_eq!(
            selected.version,
            read_yaml(&chart.path().join("Chart.yaml")).unwrap()["version"]
        );
        assert_eq!(
            selected.image("host").unwrap(),
            format!("localhost:5001/host:host-build@sha256:{}", "a".repeat(64))
        );
        for (name, entry) in selected.values()["platform"].as_object().unwrap() {
            if let Some(image) = entry["image"].as_str().filter(|image| !image.is_empty()) {
                assert_eq!(selected.image(name).unwrap(), image);
            }
        }
        for (name, entry) in selected.values()["platform"]["roles"].as_object().unwrap() {
            assert_eq!(selected.image(name).unwrap(), entry["image"]);
        }
        assert!(selected.image("runner").is_err());
        assert!(selected.image("unknown").is_err());
    }

    #[tokio::test]
    async fn selection_requires_each_selected_core_image() {
        let chart = prepared_chart();
        let mut values = select(chart.path(), None, &[], None).await.unwrap().values;
        let mut pointers = Vec::new();
        image_pointers(&values["platform"], "/platform", &mut pointers);
        for pointer in pointers {
            let original = values.pointer_mut(&pointer).unwrap().take();
            for missing in [Value::Null, json!("")] {
                *values.pointer_mut(&pointer).unwrap() = missing;
                write_values(&chart, &values);
                assert!(
                    select(chart.path(), None, &[], None).await.is_err(),
                    "{pointer}"
                );
            }
            *values.pointer_mut(&pointer).unwrap() = original;
        }
    }

    #[tokio::test]
    async fn selection_validates_all_selected_images_recursively() {
        let chart = prepared_chart();
        let mut values = select(chart.path(), None, &[], None).await.unwrap().values;
        let digest = "a".repeat(64);
        values["platform"]["extra"] =
            json!({"nested": [{"image": format!("extra.example/optional@sha256:{digest}")}]});
        let mut pointers = Vec::new();
        image_pointers(&values["platform"], "/platform", &mut pointers);
        write_values(&chart, &values);
        assert!(select(chart.path(), None, &[], None).await.is_ok());
        for pointer in pointers {
            let original = values.pointer_mut(&pointer).unwrap().take();
            let image = original.as_str().unwrap();
            let (reference, _) = image.split_once('@').unwrap();
            for invalid in [
                json!(reference),
                json!(format!("{image}@sha256:{digest}")),
                json!(format!("bad space@sha256:{digest}")),
                json!(42),
            ] {
                *values.pointer_mut(&pointer).unwrap() = invalid;
                write_values(&chart, &values);
                assert!(
                    select(chart.path(), None, &[], None).await.is_err(),
                    "{pointer}"
                );
            }
            *values.pointer_mut(&pointer).unwrap() = original;
        }
    }
}
