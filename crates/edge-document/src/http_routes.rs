//! Project the edge release's attachments into ingress routes.

use crate::{AdmittedServingManifest, CatalogIdentityError};
use wamn_routes::http_route_data::{RouteDefinition, route_definition};

/// Prepare the route table from an edge bundle manifest.
///
/// Refuse HTTP and studio attachments with invalid route definitions.
pub fn route_data(
    release: &AdmittedServingManifest,
    operation_deadline_ms: u64,
) -> Result<Vec<RouteDefinition>, CatalogIdentityError> {
    let manifest = release.manifest();
    let mut routes = Vec::new();
    for (id, attachment) in &manifest.attachments {
        let Some(operation) = manifest.route(
            &attachment.package_id,
            &attachment.component,
            &attachment.operation,
        ) else {
            continue;
        };
        let signs_files = manifest
            .signs_file_results(
                &operation.package_id,
                &operation.component,
                &operation.operation,
            )
            .map_err(|error| CatalogIdentityError::InvalidDefinition {
                message: format!("attachment {id} has invalid signed file results: {error}"),
            })?;
        let (_, definition) = route_definition(
            id,
            &attachment.definition,
            &attachment.auth_policy,
            &operation.operation,
            operation.type_,
            operation.supports_changes,
            operation
                .reads
                .iter()
                .map(|relation| (relation.schema.as_str(), relation.relation.as_str())),
            operation.revision.as_deref(),
            operation.idempotency.as_deref(),
            signs_files,
            release.digest(),
            operation_deadline_ms,
        )
        .ok_or_else(|| CatalogIdentityError::InvalidAttachmentAuthPolicy {
            attachment_id: id.clone(),
        })?;
        if let Some(definition) = definition {
            routes.push(definition);
        } else if matches!(
            attachment.definition["type"].as_str(),
            Some("http" | "studio")
        ) {
            return Err(CatalogIdentityError::InvalidDefinition {
                message: format!("attachment {id} has an invalid route definition"),
            });
        }
    }
    Ok(routes)
}
