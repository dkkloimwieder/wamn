# Cluster tests

Cluster tests exercise deployed artifacts, broker configuration, authenticated routes, and process boundaries.
A successful local invocation does not establish packaging, delivery, readiness, or shutdown behavior.
Use [running tests](../operations/running-tests.md) for prerequisites, database isolation, lifecycle commands, and owned cleanup.

The journeys in `wamn-journey-tests` apply environments and deploy applications through `wamn` on an installed kind platform.
Use the [kind procedure](../operations/running-tests.md#development-on-kind) for platform setup and test commands.
See [removed coverage](../operations/running-tests.md#removed-application-cluster-coverage) for test combinations that have no replacement.
Use the [deployed queue recovery case](../operations/running-tests.md#deployed-queue-recovery-on-wamn-dev) to observe recovery after a host stops during a run.

## Test owners

The application Rust tests own setup decisions, provisioning calls, assertions, results, and cleanup.
Thin lifecycle entrypoints perform explicit container, cluster, and image operations.
Shared platform helpers do not own the application's business assertions.

Exercise the actual released guest and its required host services.
Observe readiness, workload identity, image identity, and environment boundaries through the selected case.
For event features, use the real broker delivery path described in [application tests](application-tests.md#committed-events).
Process and connection failures need tests when their guarantees are affected.
A simulated outcome does not establish that a real process recovers or cleans up.

## Completion

`cargo xtask test-changes --base main` lists the packages that a change selects, with their test commands.
Run one cluster case by its exact name. [Run one ignored test](../operations/running-tests.md#ignored-tests)
A cluster case reads each `env:` input with `std::env::var`. A missing variable fails the case with the error `environment variable not found`.
The error does not name the variable. Compare the marker of the case with the variables that you set.
Read the result in the Cargo test output.
If `WAMN_RESULTS` names a directory, a failed journey saves evidence there before cleanup. [Capture a run](../operations/running-tests.md#capture-a-run)
Use the case's declared finite step, retry, and timeout limits.
Inspect the runner's cleanup result after success, failure, or handled interruption.
Record unresolved owned resources as incomplete cleanup.
Keep application assertion failures distinct from setup and cleanup failures.
Report missing prerequisites, partial execution, and failures through the [test result](evidence.md).
A ready Pod alone does not establish application correctness.
