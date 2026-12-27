use super::{
    AuthoredHttpRoute, AuthoredRoute, BTreeMap, BTreeSet, PathBuf, PublishManifestError,
    PublishManifestErrorType, RouteContracts, ServingAttachment, canonical_http_route_template,
    normalize_http_route,
};

pub fn merge_package_attachment_documents(
    documents: Vec<(
        PathBuf,
        BTreeMap<wamn_package::canonical_name::CanonicalName, ServingAttachment>,
    )>,
) -> Result<
    BTreeMap<wamn_package::canonical_name::CanonicalName, ServingAttachment>,
    PublishManifestError,
> {
    let mut merged = BTreeMap::new();
    let mut sources = BTreeMap::<wamn_package::canonical_name::CanonicalName, PathBuf>::new();
    for (path, attachments) in documents {
        for (attachment_id, attachment) in attachments {
            if let Some(first_path) = sources.get(&attachment_id) {
                return Err(PublishManifestError::new(
                    PublishManifestErrorType::DuplicateAttachmentId,
                    format!(
                        "attachment {attachment_id:?} occurs in package documents {} and {}; keep exactly one package owner",
                        first_path.display(),
                        path.display(),
                    ),
                ));
            }
            sources.insert(attachment_id.clone(), path.clone());
            merged.insert(attachment_id, attachment);
        }
    }
    Ok(merged)
}

/// Write each route's method from the type of the operation it calls, and
/// refuse ambiguous routes.
///
/// A release route defines its path and method. The HTTP workload's
/// `config.host` names the host.
pub fn resolve_owned_route_methods(
    mut resolved: BTreeMap<wamn_package::canonical_name::CanonicalName, ServingAttachment>,
    route_contracts: &RouteContracts,
) -> Result<
    BTreeMap<wamn_package::canonical_name::CanonicalName, ServingAttachment>,
    PublishManifestError,
> {
    validate_authored_attachment_routes(&resolved)?;
    let mut route_keys = BTreeSet::new();
    for (attachment_id, attachment) in &mut resolved {
        let method = route_method(attachment_id, attachment, route_contracts)?;
        let route = attachment
            .definition
            .as_object_mut()
            .and_then(|definition| definition.get_mut("route"))
            .and_then(serde_json::Value::as_object_mut)
            .ok_or_else(|| {
                PublishManifestError::new(
                    PublishManifestErrorType::Document,
                    format!("attachment {attachment_id:?} carries no route object"),
                )
            })?;
        let AuthoredRoute { path } = serde_json::from_value(serde_json::Value::Object(
            route.clone(),
        ))
        .map_err(|error| {
            PublishManifestError::with_source(
                PublishManifestErrorType::Document,
                format!(
                    "attachment {attachment_id:?} route must contain exactly a string path field"
                ),
                error,
            )
        })?;
        let normalized = normalize_http_route(
            &AuthoredHttpRoute {
                path,
                method: method.to_owned(),
            },
            attachment_id.as_str(),
        )
        .map_err(|error| {
            PublishManifestError::with_source(
                PublishManifestErrorType::Document,
                format!("attachment {attachment_id:?} carries an invalid route"),
                error,
            )
        })?;
        if normalized
            .path
            .starts_with(wamn_routes::host_route_path_prefix())
        {
            return Err(PublishManifestError::new(
                PublishManifestErrorType::Document,
                format!(
                    "attachment {attachment_id:?} uses the path prefix {:?} of the platform's host routes",
                    wamn_routes::host_route_path_prefix()
                ),
            ));
        }
        if reserved_stream(&normalized.path) {
            return Err(PublishManifestError::new(
                PublishManifestErrorType::Document,
                format!("attachment {attachment_id:?} uses the platform's stream prefix"),
            ));
        }
        if !route_keys.insert((
            canonical_http_route_template(&normalized.path),
            normalized.method,
        )) {
            return Err(PublishManifestError::new(
                PublishManifestErrorType::Document,
                format!(
                    "attachment {attachment_id:?} duplicates another attachment's canonical path and method"
                ),
            ));
        }
        route.insert(
            "method".to_owned(),
            serde_json::Value::String(method.to_owned()),
        );
        attachment.definition_hash = wamn_digest::canonical_json_sha256(&attachment.definition);
    }
    Ok(resolved)
}

/// The HTTP method of the operation that the attachment calls.
pub(super) fn route_method(
    attachment_id: &wamn_package::canonical_name::CanonicalName,
    attachment: &ServingAttachment,
    route_contracts: &RouteContracts,
) -> Result<&'static str, PublishManifestError> {
    let operation = &attachment.operation;
    route_contracts
        .get(&(attachment.package_id.clone(), operation.clone()))
        .map(|contract| contract.type_.http_method())
        .ok_or_else(|| {
            PublishManifestError::new(
                PublishManifestErrorType::PackageManifest,
                format!(
                    "route attachment {attachment_id:?} calls operation {operation:?}, which has no generated contract type; regenerate the package evidence"
                ),
            )
        })
}

/// Admit only package-owned route coordinates. The HTTP workload's
/// `config.host` supplies the hostname. The operation type determines the method.
pub(super) fn validate_authored_attachment_routes(
    authored: &BTreeMap<wamn_package::canonical_name::CanonicalName, ServingAttachment>,
) -> Result<(), PublishManifestError> {
    for (attachment_id, attachment) in authored {
        if attachment.definition.pointer("/route/host").is_some() {
            return Err(PublishManifestError::new(
                PublishManifestErrorType::Document,
                format!(
                    "attachment {attachment_id:?} authors route.host; remove it, because the host configuration names the route host"
                ),
            ));
        }
        if attachment.definition.pointer("/route/method").is_some() {
            return Err(PublishManifestError::new(
                PublishManifestErrorType::Document,
                format!(
                    "attachment {attachment_id:?} authors route.method; remove it, because the method follows from the operation type"
                ),
            ));
        }
    }
    Ok(())
}

// Refuse both the forwarded stream URI and its browser /api form.
fn reserved_stream(path: &str) -> bool {
    let reserved = |path: &str| matches!(path.split('/').nth(2), Some("files" | "updates"));
    reserved(path)
        || path
            .strip_prefix("/api")
            .is_some_and(|tail| tail.starts_with('/') && reserved(tail))
}

#[cfg(test)]
mod tests {
    use super::reserved_stream;

    #[test]
    fn native_stream_prefixes_are_reserved() {
        for prefix in ["files", "updates"] {
            assert!(reserved_stream(&format!("/tracker/{prefix}")));
            assert!(reserved_stream(&format!("/api/tracker/{prefix}/child")));
            assert!(!reserved_stream(&format!("/tracker/{prefix}-report")));
        }
    }
}
