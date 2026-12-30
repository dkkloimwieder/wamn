import { createMemo, For, Show } from "solid-js";
import { Button, FieldError } from "@wfe/components/fields";
import { createRows, scope, SingleFieldForm, withRefusalMessage } from "./environment-records";
import { envSegment } from "./address";
import {
  controlFields,
  permission,
  role,
  userRole,
  type PermissionRow,
  type RoleRow,
  type UserRoleRow,
} from "./control-client";
import { value } from "./outcome";
import { MissingPage, RecordLink, RecordPage } from "./page";
import { Records, StateBadge } from "./records";
import type { ScreenProps } from "./shell";

function createRoles(screen: ScreenProps) {
  const list = createRows(async () => value(await role.list(screen.transport, [scope(screen)])).roles);
  function Toggle(props: { row: RoleRow }) {
    return (
      <Show when={!props.row.admin}>
        <Button
          disabled={list.pending()}
          onClick={() =>
            void list.write(() =>
              (props.row.active ? role.deactivate : role.activate)(screen.transport, [
                { ...scope(screen), role: props.row.name },
              ]),
            )
          }
        >
          {props.row.active ? "Deactivate" : "Activate"}
        </Button>
      </Show>
    );
  }
  return { ...list, Toggle };
}

export function Roles(props: ScreenProps) {
  const list = createRoles(props);
  const base = () => `projects/${encodeURIComponent(props.params.project!)}/${envSegment(props.params.env!)}/roles`;
  return (
    <>
      <SingleFieldForm
        id="create-role"
        label={controlFields.createRole.role.title}
        submit="Create role"
        invoke={(roleName) => role.create(props.transport, [{ ...scope(props), role: roleName }])}
        refresh={list.refresh}
      />
      <Show when={list.trouble()}>{(text) => <FieldError role="alert">{text()}</FieldError>}</Show>
      <Records
        embedded
        title="Roles"
        rows={list.rows() ?? []}
        refresh={list.refresh}
        rowKey={(row) => row.name}
        columns={[
          { id: "name", header: controlFields.createRole.role.title },
          {
            id: "state",
            header: controlFields.role.active.title,
            accessorFn: (row) => (row.active ? "active" : "inactive"),
          },
          { id: "action", header: "Action" },
        ]}
        formats={{ state: "badge" }}
        cells={{
          name: (cell) => (
            <RecordLink screen={props} path={`${base()}/details/${encodeURIComponent(cell.row.name)}`}>
              {cell.row.name}
            </RecordLink>
          ),
          action: list.Toggle,
        }}
      />
    </>
  );
}

type Detail = { screen: ScreenProps; row: RoleRow };

export function Role(props: ScreenProps) {
  const list = createRoles(props);
  const current = () => list.rows()?.find((row) => row.name === props.params.role);
  return (
    <>
      <Show when={list.trouble()}>{(text) => <FieldError role="alert">{text()}</FieldError>}</Show>
      <Show when={list.rows() && !current()}>
        <MissingPage />
      </Show>
      <Show when={current()}>
        {(row) => (
          <>
            <RecordPage
              title="Role details"
              fields={[
                [controlFields.createRole.role.title, row().name],
                [controlFields.role.active.title, <StateBadge value={row().active ? "active" : "inactive"} />],
              ]}
              actions={<list.Toggle row={row()} />}
            />
            <Show when={row().admin}>
              <p>
                The admin role comes from project admin for this environment or org admin. Change those rights to change
                who holds it.
              </p>
            </Show>
            <Show when={!row().active}>
              <p>Activate this role to grant permissions or assign it to users and services.</p>
            </Show>
            <Permissions screen={props} row={row()} />
            <Holders screen={props} row={row()} />
          </>
        )}
      </Show>
    </>
  );
}

function Permissions(props: Detail) {
  const request = () => ({ ...scope(props.screen), role: props.row.name });
  const list = createRows(async () => {
    const result = await permission.list(props.screen.transport, [request()]);
    if (result.status === "refused" && result.code === "app_operations_unavailable") {
      withRefusalMessage(result);
    }
    return value(result).operations;
  });
  const groups = createMemo(() => {
    const byApp = new Map<string, PermissionRow[]>();
    for (const row of list.rows() ?? []) {
      const title = row.host_route ? "Platform" : row.served ? row.apps.join(", ") : "Not served by an app";
      const rows = byApp.get(title);
      if (rows) rows.push(row);
      else byApp.set(title, [row]);
    }
    return [...byApp];
  });
  return (
    <>
      <h2>Permissions</h2>
      <Show when={list.trouble()}>{(text) => <FieldError role="alert">{text()}</FieldError>}</Show>
      <For each={groups()}>
        {(group) => (
          <Records
            embedded
            title={group[0]}
            rows={group[1]}
            rowKey={(row) => row.operation}
            refresh={list.refresh}
            columns={[
              {
                id: "operation",
                header: controlFields.permission.operation.title,
                accessorFn: (row) => (row.served ? row.operation : `${row.operation} (not served by an app)`),
                size: 400,
              },
              {
                id: "selected",
                header: controlFields.permission.selected.title,
                accessorFn: (row) => (props.row.admin || row.selected ? "Granted" : "Not granted"),
              },
              { id: "action", header: "Action" },
            ]}
            cells={{
              action: (cell) => (
                <>
                  <Show when={!cell.row.grantable}>{cell.row.admin_only ? "Admin only" : "Every member"}</Show>
                  <Show when={!props.row.admin && (cell.row.selected || (props.row.active && cell.row.grantable))}>
                    <Button
                      disabled={list.pending()}
                      onClick={() =>
                        void list.write(() =>
                          (cell.row.selected ? permission.revoke : permission.grant)(props.screen.transport, [
                            { ...request(), operation: cell.row.operation },
                          ]),
                        )
                      }
                    >
                      {cell.row.selected ? "Revoke" : "Grant"}
                    </Button>
                  </Show>
                </>
              ),
            }}
          />
        )}
      </For>
    </>
  );
}

function Holders(props: Detail) {
  const list = createRows(async () => value(await userRole.list(props.screen.transport, [scope(props.screen)])).users);
  const holds = (user: UserRoleRow) => (props.row.admin ? user.admin_covered : user.roles.includes(props.row.name));
  const choices = createMemo(() =>
    (list.rows() ?? [])
      .filter((user) => !holds(user))
      .map((user) => ({
        value: user.id,
        label: `${user.display_name || user.email} (${user.type}, ${user.email})`,
      })),
  );
  const request = (user_id: string) => ({ ...scope(props.screen), role: props.row.name, user_id });
  return (
    <>
      <Show when={list.trouble()}>{(text) => <FieldError role="alert">{text()}</FieldError>}</Show>
      <Show when={!props.row.admin && props.row.active && choices().length}>
        <SingleFieldForm
          id="grant-role"
          label="User or service"
          submit="Grant role"
          choices={choices}
          invoke={(id) => userRole.grant(props.screen.transport, [request(id)])}
          refresh={list.refresh}
        />
      </Show>
      <Records
        embedded
        title="Users and services"
        rows={(list.rows() ?? []).filter(holds)}
        rowKey={(row) => row.id}
        refresh={list.refresh}
        columns={[
          { id: "type", header: controlFields.roleUser.type.title, accessorKey: "type" },
          { id: "display_name", header: controlFields.roleUser.display_name.title, accessorKey: "display_name" },
          { id: "email", header: controlFields.roleUser.email.title, accessorKey: "email", size: 250 },
          ...(!props.row.admin ? [{ id: "action", header: "Action" }] : []),
        ]}
        cells={{
          action: (cell) => (
            <Button
              disabled={list.pending()}
              onClick={() => void list.write(() => userRole.revoke(props.screen.transport, [request(cell.row.id)]))}
            >
              Revoke
            </Button>
          ),
        }}
      />
    </>
  );
}
