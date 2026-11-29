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
    Ok(wamn_package::ComponentDeclaration {
        target,
        data_change: manifest
            .components
            .get(component.as_str())
            .is_some_and(|component| component.data_change.is_some()),
        component: component.to_owned(),
        interface_version: declaration.interface_version,
        operations: declaration.operations,
        connections: declaration.connections,
    })
}
