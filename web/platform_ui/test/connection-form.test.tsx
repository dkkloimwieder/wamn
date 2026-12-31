import { inspect, isDeepStrictEqual } from "node:util";
import { fireEvent, screen, waitFor, within } from "@solidjs/testing-library";
import { flush } from "solid-js";
import { expect, it, vi } from "vitest";
import type { JsonValue } from "@wamn/web-runtime";
import "../src/layout";
import { controlSections } from "../src/projects";
import { catalog } from "./connection-types";
import { input, renderControl } from "./fixtures";

const scope = { project: "widgets", env: "dev" };
const request = { ...scope, name: "orders" };
const path = "projects/widgets/dev/connections/";
const details = "details/orders";
const http = { "primary-authority": "api.example", "tls-verification": "verify-authority" };
const token_url = "https://login.example/token";
const jwt = "oauth2_jwt_bearer";
const oauth = "oauth2_authorization_code";
const advice = "If you change an authentication parameter, authorize the connection again.";
const google = "google_service_account";
const secret = "private-test-material";
const key = {
  type: "service_account",
  client_email: "user@example.org",
  private_key_id: "id",
  token_uri: token_url,
  private_key: secret,
};
const issuer = { issuer: key.client_email, token_url, key_id: key.private_key_id };
const signed = { algorithm: "RS256", scope_separator: " ", key_id: "id", token_url };
const storage = { container: "images", prefix: "public" };
const defaults = { authority: null, external_system: null, log_level: "warn", log_payload: true };
type ErrorReply = { code: string; detail: Record<string, string> };
function mount(
  page: string,
  options: {
    denied?: boolean;
    auth?: string;
    disabled?: boolean;
    parameters?: JsonValue;
    system?: string;
    extra?: Record<string, JsonValue>;
    wait?: Promise<void>;
    error?: ErrorReply;
    copied?: JsonValue;
    admin?: boolean;
  } = {},
) {
  const writes: { route: string; value: Record<string, unknown> }[] = [];
  const types = catalog(options.extra);
  const row = {
    ...request,
    ...defaults,
    authority: "stored.example",
    integration_type:
      types.find((type) => type.auth_types.some((method) => method.code === options.auth))?.code ?? "http",
    auth_type: options.auth ?? "http_basic",
    status: options.disabled ? "disabled" : "active",
    parameters: options.parameters ?? http,
    active_generation: 7,
    external_system_id: options.system ?? null,
    log_level: "info",
    log_payload: false,
    credential_created_at: null,
    credential_created_by: null,
    refresh_status: null,
    expires_at: null,
  };
  const fetch: typeof globalThis.fetch = async (url, init) => {
    const route = new URL(String(url), "http://fixture").pathname.slice("/wamn_control/".length);
    const result = (value: unknown) => Response.json([{ value }]);
    if (route === "connection/list") return result({ connections: [] });
    if (route === "env/list")
      return result({ envs: ["dev", "stage", "prod"].map((name) => ({ name, state: "active" })), next_cursor: null });
    if (route === "connection/get")
      return result({ ...row, redirect_uri: row.auth_type === oauth ? "https://console.example/callback" : undefined });
    if (route === "integration_type/list")
      return result({
        integration_types: [
          ...types,
          ...[{ code: "edge" }, { code: "local", local_only: true }, { code: "guest", runtime_type: "wasm" }].map(
            (extra) => ({ ...types[0], ...extra, versions: [] }),
          ),
        ],
      });
    if (route === "external_system/list") return result({ external_systems: [{ id: "one", name: "Billing" }] });
    const [{ request_id, value }] = JSON.parse(String(init?.body));
    writes.push({ route, value });
    if (options.wait) await options.wait;
    if (options.error) {
      const error = options.error;
      options.error = undefined;
      return Response.json([{ request_id, error }]);
    }
    if (route === "connection/test") return Response.json([{ request_id, value: { ok: false, error: "401" } }]);
    if (route === "connection/write")
      Object.assign(row, {
        auth_type: value.auth_type,
        integration_type: value.integration_type,
        parameters: value.parameters,
        external_system_id: value.external_system ? "one" : null,
      });
    if (route === "connection/activate") row.status = "active";
    return Response.json([{ request_id, value: { ...row, parameters: options.copied ?? row.parameters } }]);
  };
  const view = renderControl(path + page, controlSections, fetch, {
    org_admin: options.admin ?? false,
    projects: [{ project: "widgets", admin_envs: options.denied ? ["stage"] : ["dev", "stage"] }],
  });
  return { writes, row, view };
}
const field = (label: string) => screen.getByLabelText<HTMLInputElement>(label);
function set(label: string, value: string) {
  const control = field(label);
  if (control.tagName === "SELECT") {
    fireEvent.change(control, { target: { value } });
    flush();
  } else input(control, value);
}
async function click(name: string) {
  fireEvent.click(await screen.findByRole("button", { name }));
  flush();
}
async function create(type: string, auth: string) {
  await screen.findByLabelText("Integration type");
  set("Name", request.name);
  set("Integration type", type);
  set("Authentication type", auth);
  if (type === "http") {
    set("Server address", http["primary-authority"]);
    set("Certificate check", http["tls-verification"]);
  } else {
    set("Bucket", storage.container);
    set("Path prefix", storage.prefix);
  }
}
function chooseFile(content: string) {
  const file = new File([content], "account.json");
  Object.defineProperty(file, "text", { value: async () => content });
  fireEvent.change(field("Google key file"), { target: { files: [file] } });
  flush();
}
const client = { client_id: "client", token_url };
const cases: Record<string, { auth?: Record<string, JsonValue>; credential?: Record<string, string> }> = {
  none: {},
  http_basic: { credential: { username: "user", password: secret } },
  api_key: { auth: { in: "header", name: "X-Key" }, credential: { key: secret } },
  hmac: { auth: { header: "X-Signature", algorithm: "sha256" }, credential: { secret } },
  oauth2_client_credentials: { auth: { ...client, scopes: [] }, credential: { client_secret: secret } },
  oauth2_client_credentials_jwt: { auth: { ...client, ...signed }, credential: { private_key: secret } },
  oauth2_jwt_bearer: { auth: { ...issuer, ...signed }, credential: { private_key: secret } },
  oauth2_authorization_code: {
    auth: { ...client, authorize_url: "https://login.example/start", scopes: ["read", "write"] },
    credential: { client_secret: secret },
  },
  aws_sigv4: {
    auth: { region: "west", service: "sqs" },
    credential: { access_key_id: "id", secret_access_key: secret },
  },
  google_service_account: {
    credential: { client_email: key.client_email, private_key_id: key.private_key_id, private_key: secret },
  },
  s3: { credential: { ACCESS_KEY_ID: "id", ACCESS_SECRET_KEY: secret } },
};
it.each(
  catalog().flatMap((type) =>
    type.auth_types.map(
      (method) =>
        [
          type.code,
          method.code,
          { ...method.parameter_schema.properties, ...method.credential_schema?.properties },
        ] as const,
    ),
  ),
)("creates %s with %s", async (type, method, properties) => {
  const { writes } = mount("create");
  await create(type, method);
  expect(screen.queryByText(advice)).toBeNull();
  const { auth, credential } = cases[method]!;
  const endpoint = "https://s3.example";
  if (type === "s3") set("Endpoint", endpoint);
  const parameters =
    type === "http"
      ? { ...http, ...(auth ? { auth } : {}) }
      : type === "gcs"
        ? { ...storage, provider: "gcs" }
        : { ...storage, endpoint };
  for (const [name, value] of Object.entries({ ...auth, ...credential })) {
    if (name === "scope_separator" || value === "sha256" || (Array.isArray(value) && !value.length)) continue;
    set(properties[name]!.title, Array.isArray(value) ? value.join("\n") : String(value));
  }
  await click("Create connection");
  await screen.findByRole("link", { name: "Edit" });
  expect(window.location.pathname.endsWith(path + details)).toBe(true);
  const expected = {
    ...request,
    ...defaults,
    parameters,
    auth_type: method,
    integration_type: type,
    credential: credential ? JSON.stringify(credential) : null,
    expected_generation: 0,
  };
  expect(isDeepStrictEqual(writes, [{ route: "connection/write", value: expected }])).toBe(true);
  if (method === oauth) {
    expect(screen.getByText("https://console.example/callback")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Authorize" })).toBeTruthy();
  }
});

it("keeps immutable and hidden parameters and resolves the external system by ID", async () => {
  const parameters = { ...http, hidden: { nested: true }, auth: { in: "query", name: "key", legacy: 7 } };
  const { writes } = mount(details + "/edit", { auth: "api_key", parameters, system: "one" });
  await screen.findByLabelText("Server address");
  for (const label of ["Name", "Integration type", "Authentication type", "External system", "Server address"])
    expect(field(label).disabled).toBe(true);
  expect(document.getElementById(field("Server address").getAttribute("aria-describedby")!)?.textContent).toContain(
    "Enter a host.",
  );
  expect(field("External system").value).toBe("Billing");
  set("Header or query name", "other");
  await click("Save changes");
  await screen.findByRole("link", { name: "Edit" });
  await screen.findByText("Billing");
  expect(writes).toEqual([
    {
      route: "connection/write",
      value: {
        ...request,
        authority: "stored.example",
        external_system: "Billing",
        expected_generation: 7,
        integration_type: "http",
        auth_type: "api_key",
        parameters: { ...parameters, auth: { ...parameters.auth, name: "other" } },
        credential: null,
      },
    },
  ]);
});

it("adds no default to the stored parameters and keeps an untouched list", async () => {
  const parameters = { ...http, auth: { ...issuer, algorithm: "RS256", scopes: [] } };
  const { writes } = mount(details + "/edit", { auth: jwt, parameters });
  await screen.findByLabelText("Log level");
  set("Log level", "error");
  await click("Save changes");
  await screen.findByRole("link", { name: "Edit" });
  expect(writes[0]?.value.parameters).toEqual(parameters);
  expect(writes[0]?.value.log_level).toBe("error");
  expect(writes[0]?.value).not.toHaveProperty("log_payload");
});

it("clears an imported key before it reads another file and when the page hides", async () => {
  mount(details + "/credential", { auth: google });
  await screen.findByLabelText("Google key file");
  const load = async () => {
    chooseFile(JSON.stringify(key));
    await waitFor(() => expect(field("Private key").value === secret).toBe(true));
  };
  await load();
  chooseFile("{}");
  await screen.findByRole("alert");
  expect(field("Private key").value.length).toBe(0);
  await load();
  fireEvent(window, new Event("pagehide"));
  flush();
  expect(field("Private key").value.length).toBe(0);
});

it("refuses to save without the stored system", async () => {
  const { writes } = mount(details + "/edit", { system: "missing" });
  await click("Save changes");
  await screen.findByText(/external system could not be found/);
  expect(writes).toEqual([]);
});

it.each(["create", "edit", "credential"])("sends an empty HTTP Basic password on %s", async (mode) => {
  const { writes } = mount(mode === "create" ? mode : details + "/" + mode);
  if (mode === "create") await create("http", "http_basic");
  await screen.findByLabelText("User name");
  expect(screen.getByText("Password").parentElement?.textContent).toBe("Password");
  set("User name", "user");
  await click(mode === "create" ? "Create connection" : mode === "edit" ? "Save changes" : "Replace credential");
  await screen.findByRole("link", { name: "Edit" });
  const credential = JSON.stringify({ username: "user", password: "" });
  if (mode === "credential") {
    expect(writes).toEqual([{ route: "connection/set_credential", value: { ...request, credential } }]);
    return;
  }
  const value = {
    ...request,
    ...(mode === "create"
      ? { ...defaults, expected_generation: 0 }
      : { authority: "stored.example", external_system: null, expected_generation: 7 }),
    integration_type: "http",
    auth_type: "http_basic",
    parameters: http,
    credential,
  };
  expect(writes).toEqual([{ route: "connection/write", value }]);
});

it.each([
  ["http_basic", "User name"],
  ["api_key", "API key"],
])("refuses an empty %s replacement", async (auth, label) => {
  const { writes } = mount(details + "/credential", { auth });
  await click("Replace credential");
  await screen.findByText(label + " is required.");
  expect(writes).toEqual([]);
});

it("requires the rest of a partial credential and preserves absent auth", async () => {
  const { writes } = mount(details + "/edit");
  await screen.findByText("Leave empty to keep the current credential");
  set("Password", secret);
  await click("Save changes");
  await screen.findByRole("alert");
  expect(writes).toEqual([]);
  set("Password", "");
  await click("Save changes");
  await screen.findByRole("link", { name: "Edit" });
  expect(writes[0]?.value).toMatchObject({ expected_generation: 7, credential: null });
  expect(writes[0]?.value.parameters).toEqual(http);
});

it.each(["patternProperties", "number"])("names an unsupported schema feature %s", async (feature) => {
  const { writes } = mount("create", { extra: feature === "number" ? { type: feature } : { patternProperties: {} } });
  await screen.findByLabelText("Integration type");
  set("Integration type", "http");
  expect((await screen.findByRole("alert")).textContent).toContain(feature);
  expect(screen.getByRole<HTMLButtonElement>("button", { name: "Create connection" }).disabled).toBe(true);
  expect(writes).toEqual([]);
});

it("filters integration types and accepts the selected external system", async () => {
  const { writes } = mount("create");
  await create("http", "none");
  for (const name of ["edge", "local", "guest"]) expect(screen.queryByRole("option", { name })).toBeNull();
  set("External system", "Billing");
  set("Log level", "error");
  fireEvent.click(field("Log payloads"));
  flush();
  await click("Create connection");
  await screen.findByRole("link", { name: "Edit" });
  await screen.findByText("Billing");
  expect(writes[0]?.value).toMatchObject({ external_system: "Billing", log_level: "error", log_payload: false });
});

it.each([
  [google, token_url, ""],
  [jwt, token_url, "login.example:443"],
  [jwt, "https://login.example:8443/token", "login.example:8443"],
])("imports a Google key for %s at %s", async (method, address, authority) => {
  const { writes } = mount("create");
  await create(method === google ? "gcs" : "http", method);
  const pem = field("Private key");
  expect(pem.tagName).toBe("TEXTAREA");
  expect(pem.getAttribute("autocomplete")).toBe("off");
  expect(pem.getAttribute("spellcheck")).toBe("false");
  chooseFile(JSON.stringify({ ...key, token_uri: address }));
  await waitFor(() => expect(pem.value === secret).toBe(true));
  expect(field("Google key file").value).toBe("");
  await click("Create connection");
  await screen.findByRole("link", { name: "Edit" });
  const value = writes[0]!.value;
  expect(value.credential === JSON.stringify(cases[method]!.credential)).toBe(true);
  if (method === jwt)
    expect(value.parameters).toEqual({
      ...http,
      auth: { ...issuer, ...signed, token_url: address, token_authority: authority },
    });
  expect(pem.value.length).toBe(0);
});

it.each(["type", "scheme", "host", "missing", "non-text", "syntax"])(
  "refuses a bad Google file (%s) without displaying it",
  async (problem) => {
    mount(details + "/credential", { auth: google });
    await screen.findByLabelText("Google key file");
    const contents: Record<string, unknown> = { ...key };
    if (problem === "type") contents.type = "user";
    if (problem === "scheme") contents.token_uri = "http://example.org";
    if (problem === "host") contents.token_uri = "https://";
    if (problem === "missing") delete contents.client_email;
    if (problem === "non-text") contents.private_key_id = 42;
    chooseFile(problem === "syntax" ? secret : JSON.stringify(contents));
    const message = await screen.findByRole("alert");
    expect(message.textContent?.includes(secret)).toBe(false);
    expect(field("Private key").value.length).toBe(0);
    expect(field("Google key file").value).toBe("");
  },
);

it.each(["issuer", "token_url", "key_id"])(
  "checks the JWT file against stored %s before replacing",
  async (fieldName) => {
    const { writes } = mount(details + "/credential", {
      auth: jwt,
      parameters: { ...http, auth: { ...issuer, ...signed, [fieldName]: "different" } },
    });
    await screen.findByLabelText("Google key file");
    chooseFile(JSON.stringify(key));
    await screen.findByText(/Use Edit/);
    expect(field("Private key").value.length).toBe(0);
    expect(writes).toEqual([]);
  },
);

it("replaces only the JWT private key when the account matches", async () => {
  const { writes } = mount(details + "/credential", {
    auth: jwt,
    parameters: { ...http, auth: { ...issuer, ...signed } },
  });
  await screen.findByLabelText("Google key file");
  expect(screen.queryByLabelText("Issuer")).toBeNull();
  chooseFile(JSON.stringify(key));
  await waitFor(() => expect(field("Private key").value === secret).toBe(true));
  await click("Replace credential");
  await screen.findByRole("link", { name: "Edit" });
  expect(
    isDeepStrictEqual(writes, [
      {
        route: "connection/set_credential",
        value: { ...request, credential: JSON.stringify({ private_key: secret }) },
      },
    ]),
  ).toBe(true);
});

it.each<[string, string, string, string?]>([
  ["connection_exists", "", "A connection with this name exists."],
  ["invalid_input", "parameters", "Control refused the parameters."],
  ["invalid_input", "parameters.auth", "Control refused the authentication parameters."],
  ["invalid_input", "credential", "Control refused the credential."],
  ["invalid_input", "name", "Control refused the name."],
  ["invalid_input", "log_level", "Control refused the log_level."],
  ["invalid_input", "name", "Choose a different name.", "Choose a different name."],
  ["immutable_field", "parameters", "Immutable field."],
  ["credential_key_unavailable", "env", "The environment has no available key for connection credentials."],
  ["deployment_in_progress", "env", "Deployment in progress."],
])("shows %s for %s and keeps the credential", async (code, part, expected, message) => {
  const detail: Record<string, string> = {};
  if (part) detail.field = part;
  if (message) detail.message = message;
  mount("create", { error: { code, detail } });
  await create("http", "http_basic");
  set("User name", "user");
  set("Password", secret);
  await click("Create connection");
  await screen.findByText(expected);
  expect(field("Password").value === secret).toBe(true);
});

it("retains edits until Load again fetches the new generation", async () => {
  const { row, writes } = mount(details + "/edit", { error: { code: "connection_changed", detail: {} } });
  await screen.findByLabelText("User name");
  set("User name", "user");
  set("Password", secret);
  set("Log level", "trace");
  await click("Save changes");
  await screen.findByText("The connection changed after you opened it. Load it again.");
  row.active_generation = 9;
  row.log_level = "critical";
  expect(field("Log level").value).toBe("trace");
  expect(field("Password").value === secret).toBe(true);
  await click("Load again");
  await waitFor(() => expect(field("Log level").value).toBe("critical"));
  expect(field("Password").value.length).toBe(0);
  await click("Save changes");
  await screen.findByRole("link", { name: "Edit" });
  expect(writes.map(({ value }) => value.expected_generation)).toEqual([7, 9]);
  expect(writes[1]?.value.credential === null).toBe(true);
});

it("clears the whole credential on type change and leaving and keeps it out of browser history, storage and logs", async () => {
  const spies = (["log", "info", "warn", "error", "debug"] as const).map((method) =>
    vi.spyOn(console, method).mockImplementation(() => {}),
  );
  try {
    const { view } = mount("create");
    await create("http", "http_basic");
    for (const change of ["Authentication type", "Integration type", "leave"]) {
      const user = field("User name");
      const password = field("Password");
      expect(password.type).toBe("password");
      expect(password.autocomplete).toBe("new-password");
      expect(password.getAttribute("spellcheck")).toBe("false");
      set("User name", "user");
      set("Password", secret);
      await waitFor(() => expect(password.value === secret).toBe(true));
      if (change === "leave") {
        view.unmount();
        flush();
      } else {
        set(change, change === "Integration type" ? "gcs" : "none");
        if (change === "Integration type") set(change, "http");
        set("Authentication type", "http_basic");
        expect(field("Password").value.length).toBe(0);
      }
      expect([password.value.length, user.value.length]).toEqual([0, 0]);
      expect(
        [window.location.href, JSON.stringify(localStorage), JSON.stringify(sessionStorage)].some((text) =>
          text.includes(secret),
        ),
      ).toBe(false);
    }
    expect(spies.some((spy) => inspect(spy.mock.calls, { depth: null }).includes(secret))).toBe(false);
  } finally {
    for (const spy of spies) spy.mockRestore();
  }
});

it.each([true, false])("tests unsaved values without writing (new credential %s)", async (replace) => {
  const { writes } = mount(details + "/edit");
  await screen.findByLabelText("Certificate check");
  set("Certificate check", "disabled");
  if (replace) {
    set("User name", "user");
    set("Password", secret);
  }
  await click("Test");
  await screen.findByText("The test failed: 401.");
  expect(
    isDeepStrictEqual(writes, [
      {
        route: "connection/test",
        value: {
          ...request,
          parameters: { ...http, "tls-verification": "disabled" },
          credential: replace ? JSON.stringify(cases.http_basic!.credential) : null,
          version: null,
        },
      },
    ]),
  ).toBe(true);
});

it.each([...new Set(catalog().flatMap((type) => type.auth_types.map((method) => method.code)))])(
  "shows authorization advice only for authorization code edits (%s)",
  async (auth) => {
    mount(details + "/edit", { auth });
    await screen.findByRole("button", { name: "Save changes" });
    expect(!!screen.queryByText(advice)).toBe(auth === oauth);
  },
);

it("omits Test when editing authorization code parameters", async () => {
  mount(details + "/edit", { auth: oauth });
  await screen.findByRole("button", { name: "Save changes" });
  expect(screen.queryByRole("button", { name: "Test" })).toBeNull();
});

it.each([false, true])(
  "offers administered sources and confirms copying before authorization advice (org admin %s)",
  async (admin) => {
    const auth = { ...client, scopes: ["read"] };
    const { writes } = mount(details + "/copy", {
      admin,
      auth: oauth,
      parameters: { ...http, auth },
      copied: { ...http, auth: admin ? { scopes: ["read"], ...client } : { ...auth, client_id: "other" } },
    });
    fireEvent.keyDown(await screen.findByRole("button", { name: "Source environment" }), { key: "Enter" });
    const stage = await screen.findByRole("option", { name: "stage" });
    expect(screen.queryByRole("option", { name: "dev" })).toBeNull();
    expect(!!screen.queryByRole("option", { name: "prod" })).toBe(admin);
    fireEvent.keyDown(stage, { key: "Enter" });
    flush();
    await click("Copy parameters");
    const dialog = within(await screen.findByRole("alertdialog"));
    expect(dialog.getByText(/replaces the current parameters and keeps the current credential/)).toBeTruthy();
    expect(writes).toEqual([]);
    fireEvent.click(dialog.getByRole("button", { name: "Copy" }));
    await screen.findByText(admin ? "Parameters copied." : "Parameters copied. Authorize this connection again.");
    expect(writes).toEqual([{ route: "connection/copy", value: { ...request, source_env: "stage" } }]);
  },
);

it.each(["none", "http_basic"])("activates with %s", async (auth) => {
  const { writes } = mount(details, { disabled: true, auth });
  fireEvent.click(await screen.findByRole("link", { name: "Activate" }));
  await screen.findByRole("button", { name: "Activate connection" });
  expect(screen.queryByLabelText("Name")).toBeNull();
  if (auth === "http_basic") {
    await click("Activate connection");
    await screen.findByRole("alert");
    expect(writes).toEqual([]);
    set("User name", "user");
    set("Password", secret);
  } else expect(screen.queryByLabelText("Password")).toBeNull();
  await click("Activate connection");
  await screen.findByRole("link", { name: "Edit" });
  const credential = auth === "none" ? null : JSON.stringify(cases.http_basic!.credential);
  expect(isDeepStrictEqual(writes, [{ route: "connection/activate", value: { ...request, credential } }])).toBe(true);
});

it.each(["edit", "copy", "activate", "credential", "none"])(
  "refuses an unavailable action by address (%s)",
  async (action) => {
    mount(details + "/" + (action === "none" ? "credential" : action), {
      disabled: action !== "activate" && action !== "none",
      auth: action === "none" ? "none" : "http_basic",
    });
    await screen.findByRole("link", { name: "Back to connection" });
    expect(screen.getByRole("alert").textContent).toBeTruthy();
    expect(document.querySelector("form")).toBeNull();
  },
);

it("allows one pending save and ignores its answer after Cancel", async () => {
  let finish!: () => void;
  const wait = new Promise<void>((resolve) => {
    finish = resolve;
  });
  const { writes } = mount("create", { wait });
  await create("http", "none");
  const save = screen.getByRole<HTMLButtonElement>("button", { name: "Create connection" });
  fireEvent.click(save);
  await waitFor(() => expect(save.disabled).toBe(true));
  fireEvent.submit(save.form!);
  await waitFor(() => expect(writes).toHaveLength(1));
  await click("Cancel");
  await screen.findByRole("table", { name: "Connections" });
  finish();
  await new Promise((resolve) => setTimeout(resolve, 0));
  flush();
  expect(window.location.pathname.endsWith(path.slice(0, -1))).toBe(true);
  expect(writes).toHaveLength(1);
});

it.each(["create", details + "/edit", details + "/activate", details + "/credential", details + "/copy"])(
  "denies the direct address without permission for %s",
  async (page) => {
    const { writes } = mount(page, { denied: true });
    await screen.findByRole("heading", { name: "No page here" });
    expect(writes).toEqual([]);
  },
);
