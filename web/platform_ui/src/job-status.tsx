import { createSignal, For, onCleanup, Show, untrack } from "solid-js";
import { FieldError } from "@wfe/components/fields";
import { controlFields, envRoutes, operation, type OperationStatusResult } from "./control-client";
import { errorMessage, value } from "./outcome";
import type { ScreenProps } from "./shell";

// Match the operation Job deadline in crates/kubernetes/src/job.rs.
const JOB_POLL_LIMIT_MINUTES = 15;

export function JobStatus(props: {
  transport: ScreenProps["transport"];
  target: { project: string; env: string };
  job: string;
  showEnvironment?: boolean;
  status?: typeof operation.status;
  onDone: (error?: string, state?: OperationStatusResult["state"]) => void;
}) {
  const job = untrack(() => props.job);
  const [observed, setObserved] = createSignal<OperationStatusResult>({ job, state: "pending", log: "" });
  const controller = new AbortController();
  let timer: ReturnType<typeof setTimeout> | undefined;
  const stop = () => {
    controller.abort();
    clearTimeout(timer);
    clearTimeout(deadline);
  };
  const finish = (error?: string, state?: OperationStatusResult["state"]) => {
    stop();
    props.onDone(error, state);
  };
  const deadline = setTimeout(() => {
    finish(`The Job did not report a final status within ${JOB_POLL_LIMIT_MINUTES} minutes.`);
  }, JOB_POLL_LIMIT_MINUTES * 60_000);
  onCleanup(stop);
  const poll = async () => {
    try {
      const next = value(
        await (props.status ?? operation.status)(props.transport, [{ ...props.target, job }], {
          signal: controller.signal,
        }),
      );
      if (controller.signal.aborted) return;
      setObserved(next);
      if (next.state === "pending" || next.state === "running") {
        timer = setTimeout(() => void poll(), 1000);
      } else {
        finish(undefined, next.state);
      }
    } catch (error) {
      if (!controller.signal.aborted) finish(errorMessage(error));
    }
  };
  void untrack(poll);
  return (
    <div
      role="region"
      aria-label={props.showEnvironment ? `Operation status for ${props.target.env}` : "Operation status"}
    >
      <Show when={props.showEnvironment}>
        <p>Environment: {props.target.env}</p>
      </Show>
      <p>Job: {observed().job}</p>
      <p role="status">
        {controlFields.operation.state.title}: {observed().state}
      </p>
      <pre aria-label={controlFields.operation.log.title}>{observed().log}</pre>
    </div>
  );
}

export type EnvironmentJob = { env: string; job: string };

export function createToggleJobs(onDone: () => void) {
  const [jobs, setJobs] = createSignal<readonly EnvironmentJob[]>([]);
  const [running, setRunning] = createSignal(false);
  let remaining = 0;
  const start = (submitted: readonly EnvironmentJob[]) => {
    remaining = submitted.length;
    setRunning(remaining > 0);
    setJobs(submitted);
  };
  function Jobs(props: { transport: ScreenProps["transport"]; project: string }) {
    return (
      <For each={jobs()}>
        {({ env, job }) => {
          const [failure, setFailure] = createSignal<string>();
          return (
            <>
              <JobStatus
                transport={props.transport}
                target={{ project: props.project, env }}
                job={job}
                showEnvironment
                status={envRoutes.operationStatus}
                onDone={(error, state) => {
                  if (error) setFailure(error);
                  else if (state === "failed") setFailure("The Job failed.");
                  if (--remaining === 0) {
                    setRunning(false);
                    onDone();
                  }
                }}
              />
              <Show when={failure()}>
                {(message) => (
                  <FieldError role="alert">
                    {env}: {message()}
                  </FieldError>
                )}
              </Show>
            </>
          );
        }}
      </For>
    );
  }
  return { start, running, Jobs };
}
