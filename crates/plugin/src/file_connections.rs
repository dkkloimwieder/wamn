//! Login-targeted lookup of active file connections.

use std::{fmt, sync::Arc};

use serde_json::Value;
use uuid::Uuid;
use wamn_app::app_config::AppConfig;

use crate::blobstore::file_route::{FileError, FileRefusal, failed, refused};

/// Active generation selected by the registry reader.
#[derive(Debug, Clone)]
pub(crate) struct FileConnection {
    pub(crate) id: String,
    pub(crate) generation: i64,
    pub(crate) definition: Value,
    pub(crate) read_only: bool,
}

/// Login-targeted registry lookup of active store generations.
/// Existing files use their connection identity without a binding.
pub struct RegistryFileConnections {
    pub release: Arc<AppConfig>,
    pub facts: Arc<wamn_connection::connection_facts::ConnectionFacts>,
}
impl fmt::Debug for RegistryFileConnections {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegistryFileConnections")
            .field("project", &self.release.project)
            .field("env", &self.release.env)
            .finish_non_exhaustive()
    }
}
impl RegistryFileConnections {
    /// Resolve an application's binding or an existing file's active generation.
    pub(crate) async fn lookup(
        &self,
        app: &wamn_registry::AppName,
        binding: Option<&wamn_package::canonical_name::CanonicalName>,
        pinned: Option<&str>,
    ) -> Result<FileConnection, FileError> {
        if app != &self.release.app {
            return Err(refused(FileRefusal::BindingRefused, "app"));
        }
        let (id, read_only) = match binding {
            None => (
                pinned
                    .and_then(|id| id.parse::<Uuid>().ok())
                    .ok_or_else(|| refused(FileRefusal::BindingRefused, "connection"))?,
                false,
            ),
            Some(name) => {
                let (binding, package) = self
                    .release
                    .components
                    .iter()
                    .find_map(|component| {
                        wamn_app::app_config::binding(&self.release, &component.name, name.as_str())
                            .filter(|binding| {
                                binding.interface == "wasmcloud:blobstore"
                                    && pinned.is_none_or(|id| id == binding.connection_id)
                            })
                            .map(|binding| (binding, &component.package))
                    })
                    .ok_or_else(|| refused(FileRefusal::BindingRefused, "binding"))?;
                (
                    binding
                        .connection_id
                        .parse()
                        .map_err(|error| failed("binding", error))?,
                    binding
                        .mode
                        .read_only(package, &binding.name)
                        .ok_or_else(|| refused(FileRefusal::BindingRefused, "connection mode"))?,
                )
            }
        };
        let answer = self
            .facts
            .answer(&id)
            .await
            .map_err(|error| failed("binding", error))?
            .filter(|answer| {
                answer.fact.status == wamn_connection::connection_memory::ConnectionStatus::Active
            })
            .ok_or_else(|| refused(FileRefusal::BindingRefused, "connection"))?;
        let generation = &answer.generation;
        // A stored file can use its active connection without a current app declaration.
        if !matches!(generation.integration_type.as_str(), "gcs" | "s3") {
            return Err(refused(FileRefusal::BindingRefused, "connection"));
        }
        Ok(FileConnection {
            id: id.to_string(),
            generation: answer.fact.active_generation,
            definition: generation.parameters.clone(),
            read_only,
        })
    }
}
