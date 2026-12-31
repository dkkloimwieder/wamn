import { createEffect, createSignal, Show, untrack } from "solid-js";
import type { JSX } from "@solidjs/web";
import { Button } from "@wfe/components/fields";
import type { Transport } from "@wamn/web-runtime";
import { connectionDetailsPath } from "./address";
import { finishAuthorization } from "./control-client";
import { outcomeMessage } from "./host-client";
import { errorMessage } from "./outcome";
import { EntryPage, NavigationLink } from "./page";

export const callbackPath = "/oauth/callback";
type Answer = { state: string } & ({ code: string } | { error: string });
/** The answer stays in memory until control accepts or refuses it. */
export type Callback = { answer?: Answer };

export function takeCallback(): Callback | undefined {
  if (window.location.pathname !== callbackPath) return;
  const query = new URLSearchParams(window.location.search);
  window.history.replaceState(null, "", callbackPath);
  if (["state", "code", "error"].some((key) => query.getAll(key).length > 1)) return;
  const state = query.get("state");
  const code = query.get("code");
  const error = query.get("error");
  if (!state || (code !== null && error !== null)) return;
  return { answer: code ? { state, code } : error ? { state, error } : undefined };
}

export function OAuthCallback(props: { aud: string; transport: Transport; callback?: Callback }): JSX.Element {
  const callback = untrack(() => props.callback);
  const initial = callback?.answer;
  const [pending, setPending] = createSignal(false);
  const [done, setDone] = createSignal(false);
  const [link, setLink] = createSignal<string>();
  const [trouble, setTrouble] = createSignal<string>();
  const [detailText, setDetailText] = createSignal<string>();

  async function finish(): Promise<void> {
    if (!callback?.answer) return;
    const answer = callback.answer;
    callback.answer = undefined;
    setPending(true);
    setTrouble(undefined);
    let outcome;
    try {
      outcome = await finishAuthorization(props.transport, [answer]);
    } catch (error) {
      callback.answer = answer;
      setTrouble(errorMessage(error));
      return;
    } finally {
      setPending(false);
    }
    if (outcome.status === "uncertain") {
      callback.answer = answer;
      setTrouble("The result of the authorization is unknown.");
      return;
    }
    if (outcome.status === "refused" && outcome.code === "unauthenticated") {
      callback.answer = answer;
      setTrouble(outcomeMessage(outcome));
      return;
    }
    setDone(true);
    if (outcome.status === "completed") {
      setLink(`/${props.aud}/${connectionDetailsPath(outcome.value, outcome.value.name)}`);
      return;
    }
    setTrouble(outcomeMessage(outcome));
    const envelope = outcome.detail;
    if (!envelope || typeof envelope !== "object" || !("detail" in envelope)) return;
    const detail = envelope.detail;
    if (!detail || typeof detail !== "object") return;
    if (outcome.code === "provider_refused" && "error" in detail && typeof detail.error === "string") {
      if (detail.error !== "other") setDetailText(`Provider answer: ${detail.error}`);
    }
    if (outcome.code === "exchange_failed" && "reason" in detail && typeof detail.reason === "string") {
      setDetailText(`Reason: ${detail.reason}`);
    }
  }

  // Send a provider error without a click. It only records the refusal.
  createEffect(
    () => initial !== undefined && "error" in initial,
    (refused) => {
      if (refused) void finish();
    },
  );
  return (
    <EntryPage title="Connection authorization">
      <Show when={!initial}>
        <p>This page has no authorization to finish. Start the authorization again from the connection.</p>
      </Show>
      <Show when={initial && "code" in initial && !done()}>
        <p>Finish only if you just gave consent at the provider.</p>
        <Button disabled={pending()} onClick={() => void finish()}>
          Finish
        </Button>
      </Show>
      <Show when={link()}>
        {(href) => (
          <p>
            The connection is authorized. <NavigationLink href={href()}>Open connection</NavigationLink>
          </p>
        )}
      </Show>
      <Show when={trouble()}>{(message) => <p role="alert">{message()}</p>}</Show>
      <Show when={detailText()}>{(text) => <p>{text()}</p>}</Show>
    </EntryPage>
  );
}
