# Integration state

`wamn_integration` is a base package in `packages/integrations/wamn_integration`.
An integration application composes its component with an exact version and component digest.
The package uses the existing PostgreSQL host service and generated operation interfaces.
Its build output is `packages/target/wamn/wamn_integration`.

The `wamn_integration` SQL schema owns `setting` and `log`.
`setting.read` reads a JSON value by key and returns no value for an absent key.
`setting.write` inserts or replaces that value in the host transaction.
It inserts the key if absent, then updates the value in the same transaction.

`log.append` retains one row for each `(delivery_id, record_id)` tuple.
A repeated append returns the record key and leaves the existing row unchanged.
The default timestamp is the transaction start time.

All three operations are private.
The composing application owns its public entry points and permissions.
Change data capture (CDC) uses the model schemas in the package manifests.

Build the package before its consumers with `target/debug/wamn build packages/integrations/wamn_integration`.
Set `DATABASE_URL` when you [refresh or check the describe evidence](../../../docs/operations/building.md#wamn-build).
Run component unit tests in the packages workspace with `cargo test --manifest-path packages/Cargo.toml -p wamn-integration --lib`.

`setting.read` accepts optional JSON `carry` and returns it unchanged beside `value`.
This field retains schedule context without storing it.
