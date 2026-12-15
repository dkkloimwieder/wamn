The `edge_device` application processes each frame from a serial device on the edge. See the [edge architecture](../../../docs/architecture/edge.md).
It declares no SQL: no model, no relation, no connection and no migration, so its component imports no `wamn:postgres`.
Its one command `sample.read` is stateless: it takes `{"request_id", "value": {"frame", "captured_at"}}`, trims the frame, and refuses a blank frame on `value.frame`.
The edge stores the answer as the sample. If forwarding is enabled, the edge sends the sample to the configured route.
The edge service owns the committed release bundle that its tests load. [Edge bundle fixture](../../../services/edge/tests/fixtures/edge-device)
One edge test compares the device guest and declarations with the output of `cargo xtask prepare-tests`.
The device tests use the bundle's admin grant. The anonymous write test uses a temporary copy without the operation registration or grant.

[Manifest](wamn.k): Package identity and the declared command. `wamn build` compiles it to `wamn.json` in the build output.
Generated output: Derived contracts and client code. `wamn build` writes it to `packages/target/wamn/edge_device/`, outside Git.
[Component](component/): Application guest.
See [Running tests](../../../docs/operations/running-tests.md) for the preparation steps.
