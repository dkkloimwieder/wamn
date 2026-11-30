# Web

This directory holds the browser runtime and the wfe UI library.

| Path | Owner |
| --- | --- |
| [runtime](runtime/) | `@wamn/web-runtime`: the wire contract, and the transport that classifies one response |
| [wfe](wfe/README.md) | The UI library that the platform UI uses |

## Runtime

The platform UI bundles `@wamn/web-runtime` from its TypeScript source.
`apps/platform_ui/src/host-client.ts` uses it to call host operations.

To type test it, run:

```bash
cd web/runtime && tsc --project tsconfig.json
```

See how to run the runtime tests in [Running tests](../docs/operations/running-tests.md#web-runtime).
