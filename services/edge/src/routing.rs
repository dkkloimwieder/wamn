//! The edge serves HTTP route definitions and policies from its release.
use crate::release::EdgeRelease;
use wamn_app::ingress::{RoutePolicy, RouteProvider};

impl RouteProvider for EdgeRelease {
    fn lookup(
        &self,
        method: &str,
        path: &str,
    ) -> Option<&wamn_routes::http_route_data::RouteDefinition> {
        self.http_routes()
            .iter()
            .find(|route| route.method == method && route.path == path)
    }

    fn definition(
        &self,
        id: &wamn_package::canonical_name::CanonicalName,
    ) -> Option<&wamn_routes::http_route_data::RouteDefinition> {
        self.http_routes()
            .iter()
            .find(|route| route.attachment_id == id.as_str())
    }

    fn target(&self) -> &wamn_registry::ProjectEnvKey {
        &self.release().target().project_env_key
    }
    fn route(&self, id: &wamn_package::canonical_name::CanonicalName) -> Option<RoutePolicy<'_>> {
        let manifest = self.release().manifest();
        let attachment = manifest.served_attachment(id)?;
        Some(RoutePolicy {
            policy: attachment.auth_policy(),
        })
    }
}
