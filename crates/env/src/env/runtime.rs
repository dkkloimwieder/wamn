//! Select the chart pinned by the mounted control configuration.

use std::sync::Arc;

use super::Platform;

pub(super) async fn resolve_platform(platform: &mut Platform) -> anyhow::Result<()> {
    let chart = platform.chart.clone();
    let packages = Arc::clone(&platform.packages);
    let pod_registry = platform.pod_registry.clone();
    // Keep the lock heartbeat running while Helm pulls the chart.
    let chart = tokio::task::spawn_blocking(move || {
        wamn_platform_install::release_chart::bundle::select(
            &chart,
            Some(&packages.registry_auth_file),
            &packages.oci_ca_paths,
            pod_registry.as_ref(),
        )
    })
    .await??;
    chart.directory().clone_into(&mut platform.chart);
    platform.selected_chart = Some(chart);
    Ok(())
}
