import { operationReference, screenTopics } from "./screen-topics.mjs";
import { readFileSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const application = process.argv[2];
if (!application || /[\\/]/.test(application) || application === "." || application === "..") {
  throw new Error("Pass one application folder name under packages/apps, without path separators or dot segments.");
}
const word =
  application
    .split(/[^a-z0-9]+/i)
    .filter(Boolean)
    .at(-1) ?? "";
const derivedNamespace = /^[a-z]/i.test(word) ? word[0].toUpperCase() + word.slice(1) : `App${word}`;
const namespace = derivedNamespace.toLowerCase() === "host" ? "AppHost" : derivedNamespace;

const packages = fileURLToPath(new URL("../../packages/", import.meta.url));
const client = join(packages, "apps", application, "web");
// The generator uses the working directory to find configuration and dependencies.
try {
  process.chdir(client);
} catch (error) {
  if (error.code === "ENOENT" || error.code === "ENOTDIR") {
    throw new Error(`Missing application web folder: ${client}`, { cause: error });
  }
  throw error;
}

const build = join(packages, "target", "wamn");
const read = (name) => {
  const path = join(build, name);
  try {
    return JSON.parse(readFileSync(path, "utf8"));
  } catch (error) {
    if (error.code === "ENOENT" || error.code === "ENOTDIR" || error.code === "EISDIR") {
      throw new Error(`Missing build output file: ${path}`, { cause: error });
    }
    throw error;
  }
};

const documents = {
  [namespace]: read(`${application}/openapi.json`),
  Host: read("platform_ui/app.openapi.json"),
};
const { compiled_operations } = read(`${application}/wamn.json`);

const require = createRequire(join(client, "package.json"));
const generator = "@hey-api/openapi-ts/package.json";
const { createClient } = await import(
  new URL(require(generator).exports["."].import, pathToFileURL(require.resolve(generator)))
);
const output = join(client, "src", "generated");

// The generated CRUD contract gives these standard refusals no explicit source.
// Input validation rejects malformed input. Record and cursor checks refuse
// against stored state (docs/architecture/data-access.md).
const generatedRefusalSources = {
  invalid_input: "malformed_input",
  not_found: "transaction_invariant",
  concurrency_conflict: "transaction_invariant",
  cursor_expired: "transaction_invariant",
};

const operations = screenTopics(compiled_operations);
const imports = [];
const types = [];
for (const [source, document] of Object.entries(documents)) {
  if (!Object.keys(document.paths).length) continue;
  const folder = source.toLowerCase();
  await createClient({
    input: document,
    output: join(output, folder),
    plugins: ["@hey-api/typescript"],
  });
  imports.push(`import type * as ${source} from "./${folder}/types.gen.js";`);
  for (const [template, methods] of Object.entries(document.paths)) {
    for (const [verb, description] of Object.entries(methods)) {
      const { operationId } = description;
      const reference = operationReference(operationId);
      const name = reference.split(":")[1].replace("/", ".").replaceAll("-", "_");
      const method = verb.toUpperCase();
      const compiled = compiled_operations[name];
      const contract = description["x-wamn-contract"] ?? {
        errors: compiled.errors.cases.map((entry) => ({
          literal: entry.literal,
          required: entry.detail.required ?? [],
          sources: [
            entry.from ?? (compiled.input.writable_fields && generatedRefusalSources[entry.literal]) ?? [],
          ].flat(),
          text: entry.text ?? null,
        })),
      };
      const idempotencyField = compiled?.operation.idempotency_path?.split(".").at(-1);
      const requestFields = description.requestBody?.content["application/json"].schema.items.properties;
      const wrapped = Boolean(requestFields?.value);
      if (Object.hasOwn(operations, name)) throw new Error(`Duplicate operation ${name}`);
      operations[name] = {
        reference,
        idempotencyField,
        wrapped,
        route: { operation: operationId, method, template, contract },
      };

      const type = operationId
        .replace(/\.(?=\d)/g, "")
        .split(/[^a-z0-9]+/i)
        .map((word) => word.charAt(0).toUpperCase() + word.slice(1))
        .join("");
      types.push(`${JSON.stringify(name)}: { data: ${source}.${type}Data; response: ${source}.${type}Response };`);
    }
  }
}

writeFileSync(
  join(output, "operations.ts"),
  `// Generated from the application and host build outputs.\n${imports.join("\n")}\n\n` +
    `export const operations = ${JSON.stringify(operations, null, 2)} as const;\n\n` +
    `export interface OperationTypes {\n${types.join("\n")}\n}\n`,
);
