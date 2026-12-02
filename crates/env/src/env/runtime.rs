//! Select the chart pinned by the mounted control configuration.

use super::Platform;

pub(super) async fn resolve_platform(platform: &mut Platform) -> anyhow::Result<()> {
    let chart = wamn_platform_install::release_chart::bundle::select(
        &platform.chart_reference,
        Some(&platform.packages.registry_auth_file),
        &platform.packages.oci_ca_paths,
        platform.pod_registry.as_ref(),
    )
    .await?;
    platform.selected_chart = Some(chart);
    Ok(())
}
