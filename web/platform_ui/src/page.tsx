import { Dynamic, type ComponentProps, type JSX } from "@solidjs/web";
import { createEffect, Errored, For, Show, untrack, type Component } from "solid-js";
import { Field, FieldValue, FormActions, FormFieldColumns, FormGrid, FormSection, Label } from "@wfe/components";
import type { ScreenProps } from "./shell";
import { DashboardPanel, DashboardShell, EntryPanel, type DashboardShellProps } from "@wfe/components/layout";
import "./page.css";

export function Page(props: { children?: JSX.Element }) {
  return <DashboardPanel>{props.children}</DashboardPanel>;
}

type Detail = readonly [string, JSX.Element];
export function RecordPage(props: {
  title: string;
  actions?: JSX.Element;
  fields: readonly Detail[];
  children?: JSX.Element;
}) {
  const columns = () => {
    const middle = Math.ceil(props.fields.length / 2);
    return [props.fields.slice(0, middle), props.fields.slice(middle)] as const;
  };
  return (
    <>
      <Show when={props.actions}>
        <FormActions role="group" aria-label="Record actions" align="start" class="platform-commands">
          {props.actions}
        </FormActions>
      </Show>
      <FormGrid spacing="sections" fieldWidth={2}>
        <FormSection label={props.title} framed>
          <FormFieldColumns columns={columns()}>
            {(column) => (
              <For each={column()} keyed={false}>
                {(item) => (
                  <Field readonly>
                    <Label>{item()[0]}</Label>
                    <FieldValue value={item()[1]} renderValue={() => item()[1]} />
                  </Field>
                )}
              </For>
            )}
          </FormFieldColumns>
        </FormSection>
      </FormGrid>
      {props.children}
    </>
  );
}

export function RecordLink(props: { screen: ScreenProps; path: string; children: JSX.Element }): JSX.Element {
  return (
    <NavigationLink href={`/${props.screen.params.aud}/${props.path}`} navigate={() => props.screen.open(props.path)}>
      {props.children}
    </NavigationLink>
  );
}

type LinkProps = Pick<ComponentProps<"a">, "children" | "title" | "aria-current" | "onClick"> & {
  href: string;
  "data-ui-text"?: "system";
};

function AccentLink(props: LinkProps): JSX.Element {
  return <a {...props} class="platform-link" />;
}

export function NavigationLink(
  props: Omit<LinkProps, "onClick"> & { as?: "a" | Component<LinkProps>; navigate?: (path: string) => void },
): JSX.Element {
  return (
    <Dynamic
      component={props.as ?? AccentLink}
      href={props.href}
      title={props.title}
      aria-current={props["aria-current"]}
      data-ui-text={props["data-ui-text"]}
      onClick={(event) => {
        if (!props.navigate) return;
        if (
          event.defaultPrevented ||
          event.button !== 0 ||
          event.metaKey ||
          event.ctrlKey ||
          event.shiftKey ||
          event.altKey
        )
          return;
        event.preventDefault();
        props.navigate(props.href);
      }}
    >
      {props.children}
    </Dynamic>
  );
}

export function EntryPage(props: { title: string; children: JSX.Element }): JSX.Element {
  createEffect(
    () => props.title,
    (title) => {
      document.title = title + " | WAMN";
    },
  );
  return (
    <main>
      <EntryPanel>
        <h1>{props.title}</h1>
        {props.children}
      </EntryPanel>
    </main>
  );
}

export function Frame(props: DashboardShellProps): JSX.Element {
  return <DashboardShell {...props} class="platform-dashboard" />;
}

export function NotFound(props: { home?: string }): JSX.Element {
  return (
    <EntryPage title="No page here">
      <p>This address names no page.</p>
      <a class="platform-link" href={props.home ?? "/"}>
        {props.home ? "Go to audience home" : "Go home"}
      </a>
    </EntryPage>
  );
}

class PageNotFound extends Error {}

/** Replace the entire dashboard when a screen cannot find its requested detail. */
export function MissingPage(): never {
  throw new PageNotFound();
}

export function NotFoundBoundary(props: { home: string; path: string; children: JSX.Element }): JSX.Element {
  return (
    <Errored
      fallback={(error, reset) => {
        if (!(error() instanceof PageNotFound)) throw error();
        const failedPath = untrack(() => props.path);
        createEffect(
          () => props.path,
          (path) => {
            if (path !== failedPath) reset();
          },
        );
        return <NotFound home={props.home} />;
      }}
    >
      {props.children}
    </Errored>
  );
}
