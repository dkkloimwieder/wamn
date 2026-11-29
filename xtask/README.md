# Repository tasks

Run `cargo xtask --help` from the repository root. The `justfile` provides shortcuts for some tasks.

| Purpose | Commands for `cargo xtask` |
| --- | --- |
| Platform build and deployment | `build-platform`, `platform-ui-openapi`, `helm-size`, `preflight` |
| Package and component builds | `build-package`, `build-component`, `install-kcl`, `guest-rustflags`, `cranelift` |
| Repository policy and schema | `repo-lint`, `submodule-pins`, `env-schema`, `machete`, `compile-packages-alone` |
| Tests | `prepare-tests`, `test-changes`, `require-test-result`, `contract-diff`, `wasmcloud-release-tests`, `netsuite-live` |
| Local worktrees and clusters | `lane-start`, `dev-collector`, `kind-cluster-create`, `kind-cluster-delete`, `journey-cluster` |

Run `mise install` to install Helm, OpenTofu, and cargo-deny.

BuildKit imports and exports the image caches.
A failed publication stops at that step. Earlier successful pushes remain published.
The package builder owns both role component builds. The HTTP role then uses the existing control-entry composer.
Use task commands to check their external behavior. Publication needs external resources.

The `wamn-build` library in [crates/build](../crates/build/) compiles guests and coordinates package builds.
The CLI and dev loop call that library. The compiler returns generated artifacts and build facts.
Platform builds publish palette components once and write their artifact pins and declarations to `palette.json` beside the chart.

`cargo xtask repo-lint` runs repository policy checks directly in xtask.
`deny.toml` keeps the single-version rules for Wasmtime and async-nats.
The command also runs `cargo deny check bans`. `mise install` provisions the pinned cargo-deny binary.
