# Deployment files

These files supply infrastructure, platform workloads, test Jobs, and database schemas. The owning Rust libraries compose SQL fragments before installation. Use [deployment operations](../docs/operations/deployment.md) for local platform deployment, publication, and activation, and [data access](../docs/architecture/data-access.md) for database responsibilities.

- [charts/](charts/): cluster infrastructure and charts for the platform, orgs, environments, projects, and apps.
- [kind/](kind/): the local cluster configuration.
- [gcp/](gcp/): Google Cloud cost guard and file bucket policy. Deployment integration remains unfinished.
- [sql/](sql/): control, catalog, run-state, and test database schema inputs.

Platform deployment consumes a prepared chart with pinned artifacts and bundled resources.
It needs no application build, UI bundle, or source checkout.
[Local platform deployment](../docs/operations/deployment.md#local-platform) covers registry preparation, deployment, status, access, and cleanup.
