//! Attach a deployment coordinate to a compiled package declaration.

/// Take a build's declaration and attach the supplied coordinate.
pub(crate) fn package_declaration<T>(
    manifest: &mut wamn_component_policy::PackageManifest,
    component: &wamn_package::canonical_name::CanonicalName,
    target: T,
) -> anyhow::Result<wamn_package::ComponentDeclaration<T>> {
    use anyhow::Context as _;
    let declaration = manifest
        .deploy
        .as_mut()
        .and_then(|deploy| deploy.declarations.remove(component))
        .with_context(|| format!("component {component} was not compiled"))?;
    anyhow::ensure!(
        manifest
            .components
            .get(component.as_str())
            .is_some_and(|c| c.edge_connections == declaration.edge_connections),
        "component {component} has inconsistent edge connection authority"
    );
    Ok(wamn_package::ComponentDeclaration {
        target,
        component: component.to_owned(),
        interface_version: declaration.interface_version,
        operations: declaration.operations,
        edge_connections: declaration.edge_connections,
        connections: declaration.connections,
    })
}
