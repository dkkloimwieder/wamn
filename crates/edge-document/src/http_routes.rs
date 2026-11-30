//! Project the edge release's attachments into ingress routes.

use crate::AdmittedServingManifest;
use wamn_package::SignedFileReadError;
use wamn_routes::http_route_data::{RouteDefinition, route_definition};

/// Prepare the route table from an edge bundle manifest.
pub fn route_data(
    release: &AdmittedServingManifest,
    operation_deadline_ms: u64,
) -> Result<Vec<RouteDefinition>, SignedFileReadError> {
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
        let signs_files = manifest.signs_file_results(
            &operation.package_id,
            &operation.component,
            &operation.operation,
        )?;
        routes.extend(route_definition(
            id,
            &attachment.definition,
            &attachment.auth_policy,
            &release.auth_policies[id],
            &operation.operation,
            operation.type_,
            operation
                .reads
                .iter()
                .map(|relation| (relation.schema.as_str(), relation.relation.as_str())),
            operation.revision.as_deref(),
            operation.idempotency.as_deref(),
            signs_files,
            release.digest(),
            operation_deadline_ms,
        ));
    }
    Ok(routes)
}
