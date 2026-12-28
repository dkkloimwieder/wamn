import {
  callOperation,
  type InvokeOptions,
  type JsonValue,
  type OperationBinding,
  type Outcome,
  type ResponseContract,
  type Transport,
} from "@wamn/web-runtime";

interface HostOperation {
  operationId: string;
  "x-wamn-contract": ResponseContract & { authority: HostAuthority };
}

type HostAuthority =
  "member" | "org-admin" | "org-or-project-admin" | "project-admin" | "any-env-admin" | "admin" | "granted";

interface ControlPermissions {
  readonly org_admin: boolean;
  readonly projects: readonly { project: string; admin_envs: readonly string[] }[];
}

export function canAdministerControl(mine: ControlPermissions): boolean {
  return mine.org_admin || mine.projects.some((entry) => entry.admin_envs.length > 0);
}

type HostDocument = { paths: Record<string, Record<string, HostOperation>> };

type JsonMedia<Schema> = { content: { "application/json": { schema: Schema } } };

export function requestFields<Fields>(path: {
  post: { requestBody: JsonMedia<{ items: { properties: { value: { properties: Fields } } } }> };
}): Fields {
  return path.post.requestBody.content["application/json"].schema.items.properties.value.properties;
}

export function resultFields<Fields>(path: {
  get: {
    responses: {
      "200": JsonMedia<{ items: { oneOf: readonly { properties: { value?: { properties: Fields } } }[] } }>;
    };
  };
}): Fields {
  return path.get.responses["200"].content["application/json"].schema.items.oneOf[0]!.properties.value!.properties;
}

type Members<T> = unknown extends T
  ? JsonValue
  : T extends readonly (infer Item)[]
    ? readonly Members<Item>[]
    : T extends object
      ? { [Key in keyof T]: Members<T[Key]> }
      : T;

type RequestItem<Data> = Data extends { body: readonly (infer Item)[] }
  ? Members<ValueIn<Item>>
  : Data extends { query?: infer Query }
    ? [NonNullable<Query>] extends [never]
      ? Record<string, never>
      : Members<NonNullable<Query>>
    : Record<string, never>;

type ValueIn<Row> = Row extends { value: infer Value } ? Value : never;

export type OperationResult<F extends (transport: Transport, items: never) => Promise<Outcome<unknown>>> = Extract<
  Awaited<ReturnType<F>>,
  { status: "completed" }
>["value"];

function binding(template: string, operation: HostOperation, method: string): OperationBinding {
  return {
    route: { operation: operation.operationId, method, template, contract: operation["x-wamn-contract"] },
  };
}

export function hostOperations(document: unknown) {
  const bindings = new Map<string, OperationBinding>();
  const authorities = new Map<string, HostAuthority>();
  for (const [path, methods] of Object.entries((document as HostDocument).paths)) {
    const name = path.split("/").slice(-2).join(".");
    for (const [method, operation] of Object.entries(methods)) {
      bindings.set(name, binding(path, operation, method.toUpperCase()));
      authorities.set(operation.operationId, operation["x-wamn-contract"].authority);
    }
  }

  function bind<Data, Response extends readonly unknown[]>(name: string) {
    const operationBinding = bindings.get(name);
    if (!operationBinding) throw new Error(`Missing host operation ${name}`);
    const { route } = operationBinding;

    const invoke = (
      transport: Transport,
      items: readonly [RequestItem<Data>],
      options?: InvokeOptions,
      requestId?: string,
    ): Promise<Outcome<Members<ValueIn<Response[number]>>>> =>
      callOperation(
        transport,
        operationBinding,
        route.method === "GET" ? items : [{ request_id: requestId ?? crypto.randomUUID(), value: items[0] }],
        options,
      );

    return Object.assign(invoke, { route });
  }

  function controlHolds(mine: ControlPermissions): (operation: string, project?: string, env?: string) => boolean {
    return (operation, project, env) => {
      const authority = authorities.get(operation);
      switch (authority) {
        case "member":
          return true;
        case "org-admin":
          return mine.org_admin;
        case "org-or-project-admin":
          return canAdministerControl(mine);
        case "any-env-admin":
        case "granted":
        case "project-admin":
          return (
            mine.org_admin ||
            mine.projects.some(
              (entry) =>
                (project === undefined || entry.project === project) &&
                (authority === "any-env-admin" || !project || !env
                  ? entry.admin_envs.length > 0
                  : entry.admin_envs.includes(env)),
            )
          );
        default:
          return false;
      }
    };
  }

  return { bind, controlHolds };
}

export function outcomeMessage(outcome: Exclude<Outcome<unknown>, { status: "completed" }>): string {
  if (outcome.status === "refused") {
    if (outcome.text) return outcome.text;
    const words = outcome.code?.replace(/[_-]+/g, " ").trim();
    return words ? `${words.charAt(0).toUpperCase()}${words.slice(1)}.` : "The operation was refused.";
  }
  return `The result is unknown: ${outcome.reason}`;
}
