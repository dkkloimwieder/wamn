import { createMemo } from "solid-js";
import { StatusTile, TileRow } from "@wfe/components";
import { controlFields, type EnvStatusResult } from "./control-client";

function backupTile(backup?: EnvStatusResult["backup"]) {
  if (!backup) return { value: "Unknown", state: "unknown", detail: undefined } as const;
  const problem = backup.problem;
  const detail =
    problem === "cluster_missing"
      ? "Database cluster missing"
      : problem === "backup_failed"
        ? "Last backup failed"
        : problem === "read_failed"
          ? "Backup status unavailable"
          : undefined;
  if (!backup.enabled) return { value: "Off", state: problem ? "warning" : "ok", detail } as const;
  const wal =
    backup.archiving == null
      ? "WAL archiving unknown"
      : backup.archiving
        ? "WAL archiving works"
        : "WAL archiving failed";
  const last = backup.last_success
    ? `Last success ${backup.last_success}`
    : problem
      ? "No known backup"
      : "No backup yet";
  return {
    value: last,
    state: problem ? "warning" : backup.archiving == null || !backup.last_success ? "unknown" : "ok",
    detail: detail ? `${detail}. ${wal}` : wal,
  } as const;
}

export function EnvironmentTiles(props: { status?: EnvStatusResult; error?: string }) {
  const backup = createMemo(() => backupTile(props.status?.backup));
  const complete = () => {
    const rollout = props.status?.rollout;
    return (
      rollout &&
      [rollout.updated_replicas, rollout.ready_replicas, rollout.available_replicas].every(
        (count) => count === rollout.replicas,
      )
    );
  };
  const workloads = createMemo(() => {
    const entries = props.status?.workloads;
    if (!entries) return undefined;
    const ready = entries.filter((entry) =>
      entry.conditions.some((condition) => condition.type === "Ready" && condition.status === "True"),
    ).length;
    return { ready, notReady: entries.length - ready };
  });
  return (
    <TileRow gap="layout" minPanelWidth="14rem" role="region" aria-label="Environment status">
      <StatusTile
        label={controlFields.status.rollout.title}
        value={
          props.status
            ? `${props.status.rollout.ready_replicas} ready / ${props.status.rollout.replicas} total`
            : "Unknown"
        }
        state={!props.status ? "unknown" : complete() ? "ok" : "warning"}
        detail={props.error}
      />
      <StatusTile
        label={controlFields.status.backup.title}
        value={backup().value}
        state={backup().state}
        detail={props.error ?? backup().detail}
      />
      <StatusTile
        label={controlFields.status.users_with_role.title}
        value={props.status?.users_with_role ?? "Unknown"}
        state={props.status?.users_with_role == null ? "unknown" : "ok"}
        detail={props.error}
      />
      <StatusTile
        label={controlFields.status.roles.title}
        value={props.status?.roles ?? "Unknown"}
        state={props.status?.roles == null ? "unknown" : "ok"}
        detail={props.error}
      />
      <StatusTile
        label={controlFields.status.memberships.title}
        value={props.status?.memberships ?? "Unknown"}
        state={props.status?.memberships == null ? "unknown" : "ok"}
        detail={props.error}
      />
      <StatusTile
        label={controlFields.status.workloads.title}
        value={workloads() ? `${workloads()!.ready} ready / ${workloads()!.notReady} not ready` : "Unknown"}
        state={!workloads() ? "unknown" : workloads()!.notReady ? "warning" : "ok"}
        detail={props.error}
      />
    </TileRow>
  );
}
