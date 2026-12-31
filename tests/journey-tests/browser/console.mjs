import { writeFile } from "node:fs/promises";
import { createInterface } from "node:readline";
import { chromium, errors as playwrightErrors } from "playwright-core";

const timeout = 30_000;
const errors = [];
let browser, page, original, fault, origin, connections, api, stale;

const role = (type, name) => page.getByRole(type, { name, exact: true });
const button = (name) => role("button", name).click();
const link = (name) => role("link", name).click();
const text = (value) => page.getByText(value, { exact: true }).waitFor();
const field = (name) => page.getByLabel(name, { exact: true });
const details = (name) => `${connections}/details/${name}`;

function checkAddress(expected) {
  if (page.url() !== expected) throw new Error("unexpected console address");
}

async function password(label, value) {
  const input = field(label);
  if (await input.getAttribute("type") !== "password") throw new Error("unmasked secret");
  await input.fill(value);
}

async function createHttp(data, auth) {
  await button("Create connection");
  await field("Name").fill(data.name);
  await field("Integration type").selectOption({ label: "HTTP" });
  await field("Authentication type").selectOption({ label: auth });
  await field("Server address").fill(data.provider);
  await field("Certificate check").selectOption("verify-authority");
}

async function createApi() {
  await createHttp(api, "API key");
  await field("Key location").selectOption("header");
  await field("Header or query name").fill("Authorization");
  await password("API key", api.key);
  await button("Create connection");
}

async function testApi(result = "The test passed.") {
  await role("link", "Events").waitFor();
  checkAddress(details(api.name));
  await button("Test");
  await text(result);
  checkAddress(details(api.name));
}

async function deactivate(name) {
  await button("Deactivate");
  await page.getByRole("alertdialog").getByRole("button", { name: "Deactivate", exact: true }).click();
  await text("disabled");
  checkAddress(details(name));
}

function locationOf(source) {
  // Console arguments and arbitrary message text can contain credentials.
  const url = URL.canParse(source.url) ? new URL(source.url) : undefined;
  return { origin: url?.origin, line: source.lineNumber, column: source.columnNumber };
}

async function newPage() {
  const context = await browser.newContext({ acceptDownloads: false });
  context.setDefaultTimeout(timeout);
  context.on("console", (message) => {
    if (message.type() === "error") errors.push({ type: "console", ...locationOf(message.location()) });
  });
  context.on("weberror", () => {
    fault = "uncaught page error";
    errors.push({ type: fault });
  });
  await context.exposeBinding("reportViolation", () => {
    fault = "content security policy violation";
    errors.push({ type: fault });
  });
  await context.addInitScript(() => {
    document.addEventListener("securitypolicyviolation", () => void window.reportViolation());
  });
  return context.newPage();
}

async function signIn(user) {
  await role("heading", "Sign in").waitFor();
  const address = new URL(page.url());
  if (address.origin !== origin || address.search) throw new Error("unexpected sign-in address");
  await page.getByLabel("Email", { exact: true }).fill(user.email);
  await password("Password", user.password);
  await button("Sign in");
}

async function callback() {
  await role("heading", "Connection authorization").waitFor();
  if (page.url() !== origin + "/oauth/callback") fault = "unexpected callback address";
}

async function openAuthorized(name) {
  await role("link", "Open connection").waitFor();
  checkAddress(origin + "/oauth/callback");
  await link("Open connection");
  await page.locator(".ui-field").filter({ has: page.getByText("Token expiry", { exact: true }) })
    .filter({ hasText: /\d/ }).waitFor();
  checkAddress(details(name));
}

async function run(action, data) {
  switch (action) {
    case "check Playwright":
      return;
    case "sign in and open connections":
      browser = await chromium.launch({
        executablePath: data.chrome,
        headless: true,
        chromiumSandbox: true,
        handleSIGINT: false,
        handleSIGTERM: false,
        handleSIGHUP: false,
        timeout,
        args: [
          `--host-resolver-rules=MAP ${data.management} 127.0.0.1, MAP ${data.apex} 127.0.0.1`,
          `--ignore-certificate-errors-spki-list=${data.pin}`,
        ],
      });
      origin = new URL(data.home).origin;
      original = page = await newPage();
      await page.goto(data.home);
      await signIn(data.user);
      await role("heading", data.env).getByRole("link", { name: data.env, exact: true }).click();
      await link("Connections");
      await role("button", "Create connection").waitFor();
      connections = origin + new URL(page.url()).pathname;
      checkAddress(connections);
      return;
    case "create and test API connection":
      api = { name: data.name, provider: data.provider, key: `Bearer ${data.token}`, wrong: `Bearer ${data.token}-wrong` };
      await createApi();
      await testApi();
      return;
    case "test unsaved API key":
      await link("Edit");
      await password("API key", api.wrong);
      await button("Test");
      await text("The test failed: 401.");
      checkAddress(details(api.name) + "/edit");
      return;
    case "replace and test API key":
      await button("Cancel");
      for (const [key, result] of [[api.wrong, "The test failed: 401."], [api.key]]) {
        await link("Replace credential");
        await password("API key", key);
        await button("Replace credential");
        await testApi(result);
      }
      return;
    case "save the first edit":
      await link("Edit");
      await field("Log level").selectOption(data.level);
      await password("API key", api.key);
      stale = await original.context().newPage();
      page = stale;
      await page.goto(details(api.name) + "/edit");
      await field("Log level").selectOption("error");
      await password("API key", api.wrong);
      page = original;
      await button("Save changes");
      await role("link", "Edit").waitFor();
      checkAddress(details(api.name));
      return;
    case "refuse stale edit":
      page = stale;
      await button("Save changes");
      await text("The connection changed after you opened it. Load it again.");
      await role("button", "Load again").waitFor();
      checkAddress(details(api.name) + "/edit");
      if (await field("Log level").inputValue() !== "error" || await field("API key").inputValue() !== api.wrong)
        throw new Error("stale edit lost its inputs");
      await button("Load again");
      await page.locator("option:checked", { hasText: data.level }).waitFor({ state: "attached" });
      if (await field("API key").inputValue() !== "") throw new Error("Load again kept the credential");
      await page.close();
      page = original;
      return;
    case "refuse duplicate name":
      await page.goto(connections);
      await createApi();
      await text("A connection with this name exists.");
      checkAddress(connections + "/create");
      return;
    case "deactivate, activate and test API connection":
      await page.goto(connections);
      await link(api.name);
      await deactivate(api.name);
      await link("Activate");
      await password("API key", api.key);
      await button("Activate connection");
      await testApi();
      return;
    case "create OAuth connection and open events":
      await page.goto(connections);
      await createHttp(data, "OAuth authorization code");
      await field("Client ID").fill(data.client);
      await password("Client secret", data.secret);
      await field("Authorization address").fill(data.authorize);
      await field("Token address").fill(data.tokenUrl);
      await field("Scopes").fill("part");
      await button("Create connection");
      await role("link", "Events").waitFor();
      checkAddress(details(data.name));
      await page.goto(connections);
      await link(data.name);
      await link("Events");
      await role("table", "Connection events").waitFor();
      await page.goBack();
      return;
    case "authorize and allow":
      await button("Authorize");
      await button("Allow");
      await callback();
      await role("button", "Finish").waitFor();
      return;
    case "finish and verify the success event":
      await button("Finish");
      await openAuthorized(data.name);
      await link("Events");
      await role("table", "Connection events").getByRole("row")
        .filter({ hasText: "oauth_callback" }).filter({ hasText: "succeeded" }).waitFor();
      return;
    case "deactivate connection":
      page = original;
      await page.goBack();
      await deactivate(data.name);
      return;
    case "close browser":
      await browser?.close();
      return;
    case "capture failure":
      await writeFile(data.errors, JSON.stringify(errors, null, 2));
      if (!page) return;
      await page.evaluate(() => {
        history.replaceState(null, "", location.pathname);
        for (const field of document.querySelectorAll("input, select, textarea")) field.value = "";
      });
      await page.screenshot({ path: data.image, mask: [page.locator("input, select, textarea")] });
      return;
  }

  // Without a user, the case uses the first session. Identity limits the sign-ins of one user.
  page = data.user ? await newPage() : await original.context().newPage();
  await page.goto(data.url);
  const denied = action === "deny consent";
  await button(denied ? "Deny" : "Allow");
  if (data.user) await signIn(data.user);
  await callback();
  if (!denied) await button("Finish");
  switch (action) {
    case "finish CLI authorization after sign-in":
      await openAuthorized(data.name);
      return;
    case "refuse a different admin":
      await text("This authorization is unknown, used or expired. Start the authorization again.");
      break;
    case "deny consent":
      await text("The provider refused the authorization.");
      await text("Provider answer: access_denied");
      break;
    case "refuse an invalid client":
      await text("The authorization could not be completed. Start the authorization again.");
      await text("Reason: invalid_client");
      break;
    default:
      throw new Error("unknown command");
  }
  checkAddress(origin + "/oauth/callback");
}

for await (const line of createInterface({ input: process.stdin })) {
  const { action, data } = JSON.parse(line);
  let error = null;
  try {
    await run(action, data);
  } catch (cause) {
    // Keep only the Playwright operation. Even the first line can quote a field or URL.
    const operation = /^(?:page|locator|browserType|browserContext|browser)\.\w+(?=:)/.exec(cause.message);
    const type = cause instanceof playwrightErrors.TimeoutError ? "TimeoutError" : "Error";
    error = `${type}: ${operation?.[0] ?? "browser check failed"}`;
  }
  process.stdout.write(JSON.stringify(action === "capture failure" ? error : fault ?? error) + "\n");
  if (action === "close browser") break;
}
