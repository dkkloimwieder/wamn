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
  "x-wamn-contract": ResponseContract;
}

type HostDocument = { paths: Record<string, { get?: HostOperation; post?: HostOperation; put?: HostOperation }> };

type Members<T> = unknown extends T
  ? JsonValue
  : T extends readonly (infer Item)[]
    ? readonly Members<Item>[]
    : T extends object
      ? { [Key in keyof T]: Members<T[Key]> }
      : T;

type RequestItem<Data> = Data extends { body: readonly (infer Item)[] }
  ? Members<Item>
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
  for (const [path, { get, post, put }] of Object.entries((document as HostDocument).paths)) {
    const name = path.split("/").slice(-2).join(".");
    if (get) bindings.set(name, binding(path, get, "GET"));
    if (post) bindings.set(name, binding(path, post, "POST"));
    if (put) bindings.set(name, binding(path, put, "PUT"));
  }

  return function bind<Data, Response extends readonly unknown[]>(name: string) {
    const operationBinding = bindings.get(name);
    if (!operationBinding) throw new Error(`Missing host operation ${name}`);
    const { route } = operationBinding;

    const invoke = (
      transport: Transport,
      items: readonly RequestItem<Data>[],
      options?: InvokeOptions,
    ): Promise<Outcome<Members<ValueIn<Response[number]>>>> =>
      callOperation(transport, operationBinding, items, options);

    return Object.assign(invoke, { route });
  };
}
