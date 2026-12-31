import type { JsonValue } from "@wamn/web-runtime";
import type { IntegrationType } from "../src/control-client";

type Properties = Record<string, { title: string; [key: string]: JsonValue }>;
const text = (title: string, extra: Record<string, JsonValue> = {}) => ({ type: "string", title, ...extra });
const secret = (title: string) => text(title, { writeOnly: true });
const schema = (properties: Properties, required = Object.keys(properties)) => ({
  type: "object",
  properties,
  required,
  additionalProperties: false,
});
function auth(code: string, title: string, parameters: Properties = {}, credential?: Properties, required?: string[]) {
  return {
    code,
    title,
    parameter_schema: { ...schema(parameters, required), title },
    credential_schema: credential ? schema(credential) : null,
  };
}

const none = auth("none", "No authentication");
const client = { client_id: text("Client ID") };
const token = {
  token_url: text("Token address"),
  token_authority: text("Token server", { minLength: 1 }),
  scopes: { type: "array", items: { type: "string" }, title: "Scopes" },
};
const jwt = {
  ...token,
  key_id: text("Key ID"),
  algorithm: text("Algorithm", { enum: ["PS256", "ES256", "RS256"] }),
  scope_separator: text("Scope separator", { enum: [" ", ","], default: " " }),
};
const privateKey = {
  private_key: text("Private key", { writeOnly: true, contentMediaType: "application/x-pem-file" }),
};
const clientSecret = { client_secret: secret("Client secret") };
const basic = auth(
  "http_basic",
  "User name and password",
  {},
  {
    username: text("User name", { pattern: "^[^:]*$", description: "Enter a user name without a colon." }),
    password: {
      ...secret("Password"),
      minLength: 0,
      description: "Enter the password for this user. The password can be empty.",
    },
  },
);
const http = [
  none,
  basic,
  auth(
    "api_key",
    "API key",
    { in: text("Key location", { enum: ["header", "query"] }), name: text("Header or query name") },
    { key: secret("API key") },
  ),
  auth(
    "hmac",
    "HMAC signature",
    { algorithm: text("Algorithm", { enum: ["sha256"] }), header: text("Header name") },
    { secret: secret("Signing key") },
  ),
  auth("oauth2_client_credentials", "OAuth client credentials", { ...client, ...token }, clientSecret, [
    "client_id",
    "token_url",
    "scopes",
  ]),
  auth(
    "oauth2_client_credentials_jwt",
    "OAuth client credentials with a signed JWT",
    { ...client, ...jwt },
    privateKey,
    ["client_id", "token_url", "key_id", "algorithm"],
  ),
  auth(
    "oauth2_jwt_bearer",
    "OAuth JWT bearer",
    { issuer: text("Issuer"), subject: text("Subject"), ...jwt },
    privateKey,
    ["issuer", "token_url", "key_id", "algorithm"],
  ),
  auth(
    "oauth2_authorization_code",
    "OAuth authorization code",
    { ...client, authorize_url: text("Authorization address"), ...token },
    clientSecret,
    ["client_id", "authorize_url", "token_url", "scopes"],
  ),
  auth(
    "aws_sigv4",
    "AWS signature version 4",
    { region: text("Region"), service: text("Service") },
    { access_key_id: text("Access key ID"), secret_access_key: secret("Secret access key") },
  ),
];
const immutable = { immutable: true, minLength: 1 };
const storage = {
  container: text("Bucket", immutable),
  prefix: text("Path prefix", immutable),
  cdn_host: text("CDN host"),
};

function integration(code: string, title: string, parameters: Properties, methods: typeof http, required?: string[]) {
  const version = {
    integration_type: code,
    digest: null,
    operations: "read",
    exports: [],
    write_interfaces: [],
    published_at: "2026-01-01T00:00:00Z",
  };
  return {
    code,
    runtime_type: "host",
    local_only: false,
    versions: [
      { ...version, version: 1, parameter_schema: schema({ old: text("Old field") }) },
      { ...version, version: 2, parameter_schema: { title, ...schema(parameters, required) } },
    ],
    auth_types: methods.sort((a, b) => a.code.localeCompare(b.code)),
  } satisfies IntegrationType;
}
export function catalog(extra: Record<string, JsonValue> = {}) {
  return [
    integration(
      "http",
      "HTTP",
      {
        "primary-authority": text("Server address", { ...immutable, description: "Enter a host.", ...extra }),
        "tls-verification": text("Certificate check", { enum: ["disabled", "verify-authority"] }),
      },
      http,
    ),
    integration(
      "gcs",
      "Google Cloud Storage",
      { ...storage, provider: text("Provider", { immutable: true, enum: ["gcs"] }) },
      [
        none,
        auth(
          "google_service_account",
          "Google service account",
          {},
          { client_email: text("Service account email"), private_key_id: text("Private key ID"), ...privateKey },
        ),
      ],
      ["container", "prefix", "provider"],
    ),
    integration(
      "s3",
      "S3 object store",
      {
        ...storage,
        provider: text("Provider", { immutable: true, enum: ["s3"] }),
        endpoint: text("Endpoint", immutable),
        region: text("Region"),
        addressing_style: text("Addressing style", { enum: ["path", "virtual-hosted"] }),
      },
      [
        auth(
          "s3",
          "S3 access key",
          {},
          { ACCESS_KEY_ID: text("Access key ID"), ACCESS_SECRET_KEY: secret("Secret access key") },
        ),
      ],
      ["container", "prefix", "endpoint"],
    ),
  ];
}
