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

Each line in `files/sources` specifies a pod prefix, namespace and exact
container name. Tail reads both wildcard namespace patterns as `*`. Lua
checks the kubelet filename against the source and drops mismatches,
including `host-sidecar` when Tail selects `host-*.log`.

Literal namespaces must match exactly. For wildcard sources the Kubernetes
filter reads namespace labels from the API after the collector removes
event-supplied metadata. Both patterns require `wamn.dev/org-workloads=true`
and a nonempty `wamn.dev/org-name`. An org source (`*`) also requires
`wamn.dev/org=true`, and an environment source (`*--*`) requires
`wamn.dev/env=true`. The collector drops records missing the required labels.

The org label supplies the application org in the record and archive path.
Plain text, invalid events and application events from sources in platform
namespaces (fixed sources) become platform text with the observed CRI time.
A record from an org or environment namespace that is not a valid event is
never archived with its content. The collector archives a replacement record
instead: the fixed message in `files/route.lua`, time, cluster, namespace,
pod, container, the byte count of the original text, severity `info` and
audience `platform`. Panic text and other raw text from org and environment
namespaces is only in the container log files. All retained records carry the
configured cluster and the namespace, pod and container from the filename.

## Limits

The collector does not promise a whole event when a kubelet log rotation
happens inside it. Tail keeps one CRI reassembly stream for each file, so a
rotation ends the pending group. An event split this way is lost to the
archive. From an org or environment namespace, each piece becomes a
replacement record. From a platform namespace, each piece becomes platform
text. Diagnostics are best effort.

At a rotation, the kubelet renames the log file before the container runtime
creates the new one. Tail looks for the new file once, when it handles the
rename. If the file does not exist yet, only the path scan finds it. The
collector scans every second (`Refresh_Interval 1`), so it reads new lines
within about one second after a rotation. The batch upload time adds to this
before the lines are in the archive. If a file rotates again before the scan
finds it, its lines are lost to the archive. That needs a collector without
enough CPU time, because the kubelet checks log sizes every 10 seconds by
default.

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
