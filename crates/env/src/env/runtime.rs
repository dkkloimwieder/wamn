//! Select the chart pinned by the mounted control configuration.

use super::Platform;

pub(super) fn resolve_platform(platform: &mut Platform) -> anyhow::Result<()> {
    let chart = wamn_platform_install::release_chart::bundle::select(
        &platform.chart,
        Some(&platform.packages.registry_auth_file),
        &platform.packages.oci_ca_paths,
        platform.pod_registry.as_ref(),
    )?;
    chart.directory().clone_into(&mut platform.chart);
    if chart.is_downloaded() {
        platform.chart_download = Some(chart);
    }
    Ok(())
}
