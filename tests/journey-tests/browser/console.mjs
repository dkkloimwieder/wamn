import { writeFile } from "node:fs/promises";
import { createInterface } from "node:readline";
import { chromium, errors as playwrightErrors } from "playwright-core";

const timeout = 30_000;
const errors = [];
let browser, page, original, fault, origin;

const role = (type, name) => page.getByRole(type, { name, exact: true });
const button = (name) => role("button", name).click();
const link = (name) => role("link", name).click();
const text = (value) => page.getByText(value, { exact: true }).waitFor();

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
  await page.getByLabel("Password", { exact: true }).fill(user.password);
  await button("Sign in");
}

async function callback() {
  await role("heading", "Connection authorization").waitFor();
  const url = new URL(page.url());
  if (url.origin !== origin || url.pathname !== "/oauth/callback" || url.search) fault = "unexpected callback address";
}

async function openAuthorized(name) {
  await link("Open connection");
  await page.locator(".ui-field").filter({ has: page.getByText("Token expiry", { exact: true }) })
    .filter({ hasText: /\d/ }).waitFor();
  if (!new URL(page.url()).pathname.endsWith(`/${name}`)) throw new Error("another connection opened");
}

async function run(action, data) {
  switch (action) {
    case "check Playwright":
      return;
    case "sign in and open connection events":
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
      await button("Deactivate");
      await page.getByRole("alertdialog").getByRole("button", { name: "Deactivate", exact: true }).click();
      await text("disabled");
      return;
    case "close browser":
      await browser?.close();
      return;
    case "capture failure":
      await writeFile(data.errors, JSON.stringify(errors, null, 2));
      if (!page) return;
      await page.evaluate(() => {
        history.replaceState(null, "", location.pathname);
        for (const field of document.querySelectorAll("input, textarea")) field.value = "";
      });
      await page.screenshot({ path: data.image, mask: [page.locator("input, textarea")] });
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
      break;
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
