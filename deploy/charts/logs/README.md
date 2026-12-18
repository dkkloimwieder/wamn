# WAMN logs

Install release `wamn-logs` in the platform-owned `wamn-logs` namespace after
provisioning `wamn-logs-writer`. The stock Fluent Bit chart 0.59.0 runs AWS for
Fluent Bit 3.5.13 by digest. The stock config volume mounts the settings
ConfigMap read-only at `/fluent-bit/etc/conf`.

Local setup creates a new writer, updates the Secret, then removes previous
writers. Running collector pods use the new key only after a restart.
Deploying the logs release updates the
`wamn.dev/logs-revision` pod annotation to trigger that restart. Disabling
logs leaves the namespace, Secret and installed collector in place.

## Sources and access

Each line in `files/sources` is the pod, namespace and container part of a
kubelet filename. Helm adds the log directory and container ID glob. Tail
expands the path into the tag before parsing the event. Lua checks the pod
prefix, exact container and namespace from that tag against the same file.
In the namespace position, `*` means the registry OrgId and `*--*` means
`name::env_key` (`<org>--<env>`). Lua checks slug lengths, hyphens and
reserved names after glob expansion. The collector has no matching entry.

The collector drops containers without an exact source match, including
`host-sidecar` when Tail selects `host-*.log`. The configured cluster and
kubelet namespace, pod and container overwrite event fields of the same names.

The stock Kubernetes filter reads namespace labels from the API after
the collector removes any event-supplied namespace metadata. Application
records require `wamn.dev/org-workloads=true`, a matching `wamn.dev/org-name`
and either `wamn.dev/org=true` on an org namespace or `wamn.dev/env=true`
on an environment namespace. The namespace org overwrites a conflicting
event org in both the record and the archive path. Missing or mismatched
labels on application records, invalid events and unrecognized namespaces
produce platform text with the observed CRI time.

The Docker test preloads Namespace API responses as `<namespace>.namespace_meta`
files in the [Kubernetes filter cache](https://github.com/fluent/fluent-bit/blob/v5.1.5/plugins/filter_kubernetes/kube_meta.c).
The filter supplies the same `kubernetes_namespace.labels` field to Lua as
it does on the cluster.

Only host nodes need the host role toleration. Database nodes run none of
these sources. The stock HTTP probes need the health server on port 2020.
Kubelet probes originate on the local node. No pod ingress is allowed,
including metrics scraping. Egress covers DNS, the API and the object store.

## Node storage

Both writable directories survive pod replacement on the same node. Losing
the node loses both. Pod ephemeral storage limits do not cover host paths.

* `/var/lib/wamn-logs/s3` holds the single S3 output's pending batches.
  `buffer.storeDirLimitSize` sets its positive `store_dir_limit_size`.
  During an outage the plugin can discard data that does not fit. The
  5 MiB upload target can be exceeded by a complete batch. The plugin
  accounts for buffered data, not filesystem overhead.
* `/var/lib/wamn-logs/tail` holds SQLite offsets, its WAL and shared memory.
  Tail checks both inode and target filename with `DB.compare_filename On`.
  It removes stale entries after the startup scan and deletes entries when
  it stops tracking rotated or deleted files. File count and name lengths
  drive the live data size. SQLite can reuse freed pages and retain the
  peak file size. **There is no hard byte limit on the database or WAL.**
  With `DB.journal_mode WAL`, SQLite normally attempts a checkpoint at
  1,000 pages and reuses the WAL. Large transactions or blocked checkpoints
  can grow it further. A hard limit requires a node filesystem quota or a
  separately sized filesystem.

See Fluent Bit 5.1.5 [startup](https://github.com/fluent/fluent-bit/blob/v5.1.5/plugins/in_tail/tail.c),
[offset lookup](https://github.com/fluent/fluent-bit/blob/v5.1.5/plugins/in_tail/tail_db.c),
[file removal](https://github.com/fluent/fluent-bit/blob/v5.1.5/plugins/in_tail/tail_file.c)
and [SQLite checkpoints](https://sqlite.org/wal.html#checkpointing).

Tail pauses at its memory threshold. Rotation during a pause can lose
unread lines. CRI reassembly can truncate above 20 MiB. The 64M input
and emitter thresholds each allow a batch to cross the threshold. The
container limit covers parsing, Lua copies and gzip too. The initial
resource settings need measurement under concurrent large events.
