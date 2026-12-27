# Operations

These pages contain current commands and their prerequisites. Start with the development loop for an edit, then select building, tests, or deployment. Architecture owns behavior, and testing owns the meaning of results.

- [development-loop.md](development-loop.md): watch source, publish artifacts, and deploy on `kind`.
- [Follow a query from a screen](screen-updates.md) and check why a screen has stopped updating.
- [building.md](building.md): pinned toolchains, native programs, guests, and artifact comparisons.
- [running-tests.md](running-tests.md): test selection, database isolation, generation, results, and cleanup.
- Test how the queue recovers after a host stops. [Deployed queue recovery on wamn-dev](running-tests.md#deployed-queue-recovery-on-wamn-dev)
- [deployment.md](deployment.md): provisioning, release carriers, and deployed environments.
- [web-upload.md](web-upload.md): upload package clients or the platform UI, required inputs, output, and errors.
- [gcp.md](gcp.md): the Google Cloud deployment in project `wamn-dev`, step by step.
- [backup-and-recovery.md](backup-and-recovery.md): cluster backup, point-in-time recovery, and one-table recovery.
- [database-recovery.md](database-recovery.md): bring back a project database that does not start.
- [observability.md](observability.md): the trace bucket layout and the DuckDB queries of one hour.
- [collector-check-2026-12-17.md](collector-check-2026-12-17.md): the stock Fluent Bit archive check, Parquet and gzip JSON lines.
- [log-reader-check-2026-12-18.md](log-reader-check-2026-12-18.md): the DuckDB log reader binary check and its time and memory measurements.
- [db-recovery-2026-12-19.md](db-recovery-2026-12-19.md): a project database that cannot start, the recovery that works today, and the possible corrections.
- Serve the edge device, read its status, and manage stored requests. [Edge device](edge.md)
- [queued-automation.md](queued-automation.md): start, park, release, and list queued workflow runs.
