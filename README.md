# WAMN

WAMN provides application data, component execution, and generated operator interfaces on wasmCloud.
Applications declare their data and operations in `wamn.k`.
Rust owns platform behavior, and PostgreSQL stores its durable state.

Start with the [documentation index](docs/README.md) or the [architecture overview](docs/architecture/overview.md).

## Repository

| Path | Owner |
| --- | --- |
| [packages/fixtures/edge_device](packages/fixtures/edge_device/README.md) | The application that processes each device frame on the edge without SQL |
| [packages/fixtures/edge_repeater](packages/fixtures/edge_repeater/) | A handler that publishes a reading again through its device |
| [packages/integrations/https](packages/integrations/https/README.md) | One HTTPS request through a bound connection with an API key |
| [packages/integrations/netsuite](packages/integrations/netsuite/README.md) | NetSuite component with record, SuiteQL, RESTlet, and sync operations |
| [web/platform_ui](web/platform_ui/README.md) | The Solid 2 org console |
| [packages/fixtures/platform_fixture](packages/fixtures/platform_fixture/) | The application that platform tests use in place of a real one |
| [packages/fixtures/platform_fixture_overlay](packages/fixtures/platform_fixture_overlay/) | The minimal overlay above the platform fixture |
| [packages/integrations/rest_connector](packages/integrations/rest_connector/README.md) | Scheduled REST integration and consumer event workflow |
| [packages/fixtures/rest_consumer_fixture](packages/fixtures/rest_consumer_fixture/README.md) | Domain items consumed from the REST integration |
| [packages/integrations/wamn_integration](packages/integrations/wamn_integration/README.md) | Shared integration state application |
| [packages/apps/wamn_inventory](packages/apps/wamn_inventory/) | Inventory application schema and component |
| [packages/apps/wamn_issue_tracker](packages/apps/wamn_issue_tracker/) | Issue tracker schema and component |
| [guests](packages/guests/) | Platform components in the guest workspace |
| [services](services/) | Deployable native processes, including the combined HTTP and queue host, and their service tests |
| [crates](crates/) | Libraries with one directory per concern |
| [crates/schema](crates/schema/) | Normalized catalog records |
| [web](web/README.md) | Browser runtime and wfe packages |
| [xtask](xtask/) | Repository commands, build orchestration, lint, and test selection |
| [tests](tests/) | Cluster journeys |
| [test-support](test-support/) | Shared application fixtures, guest fixtures, Postgres servers, and temporary resources |
| [deploy](deploy/) | Charts, deployment configuration, and platform SQL |
| [docs](docs/README.md) | Architecture, operations, testing methods, and plans |

## Development and operations

The [operations index](docs/operations/README.md) connects commands to their prerequisites and cleanup rules.
The application READMEs above link each app's scenario, source, generated output, and tests.
The [directory map](docs/architecture/overview.md#directory-owners) names the library, service, and chart owners.
Select the relevant instructions:

- [Building](docs/operations/building.md): Pinned toolchains, native binaries, guest selection, and isolated worktrees.
- [Development loop](docs/operations/development-loop.md): Developer sessions and operator interfaces.
- [Running tests](docs/operations/running-tests.md): Test selection, database isolation, generation, SQLx preparation, and live inputs.
- Test deployed applications and process boundaries. [Cluster tests](docs/testing/cluster-tests.md)
- [Deployment](docs/operations/deployment.md): Provisioning, release carriers, and deployed environments.
