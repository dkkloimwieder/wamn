# Repository tasks

Run `cargo xtask --help` from the repository root. The `justfile` provides shortcuts for some tasks.

| Purpose | Commands for `cargo xtask` |
| --- | --- |
| Platform build and deployment | `build-platform`, `platform-ui-openapi`, `preflight` |
| Repository policy and schema | `repo-lint`, `env-schema`, `machete` |
| Tests | `prepare-tests`, `test-changes`, `require-test-result`, `netsuite-live` |
| Local worktrees and clusters | `checkout-env`, `kind-cluster-create`, `journey-cluster`, `journey-inputs` |

Run `mise install` to install KCL, Helm, OpenTofu, cargo-deny, and cargo-machete.

BuildKit imports and exports the image caches.
A failed publication stops at that step. Earlier successful pushes remain published.
The package builder owns both role component builds. The HTTP role then uses the existing control-entry composer.
Use task commands to check their external behavior. Publication needs external resources.

The `wamn-build` library in [crates/build](../crates/build/) compiles guests and coordinates package builds.
The CLI and dev loop call that library. The compiler returns generated artifacts and build facts.
Platform builds publish palette components with their declarations in the OCI manifest annotations.

`cargo xtask repo-lint` runs formatting, Clippy, dependency, and environment schema checks.
It uses `cargo deny check bans` to apply the version rules in `deny.toml`.
