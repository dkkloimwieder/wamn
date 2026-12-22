# HTTPS

Build the package with `wamn build packages/integrations/https`.

## Send a request

Grant the caller `request.send`. POST a list to `/request/send` under the application API base URL.
Use a fresh `request_id` for each new call.

```json
[{"request_id":"items-1","value":{"method":"GET","path":"/items?limit=1","headers":[{"name":"accept","value":"application/json"}],"body":null}}]
```

Use GET, POST, PUT, PATCH or DELETE. Start the path with `/` and include the query there.
The path cannot be `/` alone or start with `//`.
A null body omits the body and content type. Other values go as JSON with
`application/json` unless you supply a content type.

A successful result looks like `{"status":200,"headers":{"content-type":"application/json"},"body":[{"id":1}]}`.
Header names are lowercase. Empty bodies return null and non-JSON bodies return strings.
For a status outside 200–299, `http_error` carries the status in `detail.observed`.
The text of the answer is in `detail.body`, for example `{"code":"http_error","detail":{"observed":"404","body":"{\"message\":\"no such item\"}"}}`.
`body` is always text, also when the server sends JSON.
The package leaves `body` out if the answer is empty, is not UTF-8 or is larger than 64 KiB.
The caller sees this text, so it can contain data that the server repeats from the request.

## When the answer is lost

A success response often means only that the external system accepted the request.
Read its documentation to see whether it honors `Idempotency-Key`.
The key helps only if it does. Send one header with a nonempty value in `headers`.

```json
[{"request_id":"items-2","value":{"method":"POST","path":"/items","headers":[{"name":"Idempotency-Key","value":"create-item-42"}],"body":{"name":"Part 42"}}}]
```

If the external system uses another header name, send that name in `headers`.
The platform does not recognize it as an idempotency key.

Without `Idempotency-Key`, `outcome-unknown` means the host sent a POST or PATCH and lost the answer.
The external system can already have done the work.
Repeating the same `request_id` does not send the call again.
It returns `in-progress` and later `outcome-unknown`.
Look for the record in the external system before you send a new `request_id`.

With `Idempotency-Key`, or for GET, PUT or DELETE, a lost answer returns `retry` or `timeout`.
Repeat the same request with the same `request_id` and the same header value if present.

## Connection

As a project administrator, save this `connection.write` request in `connection.json`.
Replace the example authority with the server's origin.

```json
{
  "project":"example","env":"dev","name":"items-api",
  "integration_type":"http","auth_type":"api_key",
  "parameters":{
    "primary-authority":"https://api.example.com",
    "tls-verification":"verify-authority",
    "auth":{"in":"header","name":"authorization"}
  },
  "log_level":"info","log_payload":false
}
```

Store `{"key":"Bearer <token>"}` in a private credential file outside the repository.

```sh
chmod 600 /private/credential.json
wamn connection write --file connection.json --credential-file /private/credential.json
```

To replace the credential, update the private file and save
`{"project":"example","env":"dev","name":"items-api"}` in `target.json`.

```sh
wamn connection set-credential --file target.json --credential-file /private/credential.json
```

Pin the connection version and bind `server` in `env.yaml`.

```yaml
connections:
  items-api: {version: 1}
projects:
  - name: example
    database: {instances: 1, storage: 2Gi, cpu: 200m, memory: 256Mi}
    apps:
      https:
        connections:
          server: items-api
```

If the app is already deployed, run `wamn deploy` again after `wamn env apply`.
Deployment fixes the connection that `server` uses.

### OAuth2 client credentials

The host can get the access token from the provider for you.
Use `auth_type` `oauth2_client_credentials` and give the client in `parameters.auth`.

```json
{
  "project":"example","env":"dev","name":"items-oauth",
  "integration_type":"http","auth_type":"oauth2_client_credentials",
  "parameters":{
    "primary-authority":"https://api.example.com",
    "tls-verification":"verify-authority",
    "auth":{"client_id":"items-client","token_url":"https://api.example.com/oauth/token","scopes":["items"]}
  },
  "log_level":"info","log_payload":false
}
```

Store `{"client_secret":"<secret>"}` in the private credential file.
Use the same `wamn connection write` and `set-credential` commands as above.
The host sends the client id and secret with HTTP Basic authentication to `token_url`.
The host keeps the access token. When 60 seconds or less remain, it gets a new one.
If the provider refuses the client, the call returns `retry`.

### OAuth2 JWT bearer and Google

Some providers, Google among them, take a signed JWT as the grant.
Use `auth_type` `oauth2_jwt_bearer`. The credential is `{"private_key":"<PEM>"}`.
`parameters.auth` holds `issuer`, `token_url`, `key_id`, `algorithm` (`RS256`, `PS256` or `ES256`), `scopes` and an optional `subject`.
If `token_url` is on another origin than the API, set `token_authority` to its exact `host:port`.
The host signs a new JWT when 60 seconds or less remain on the access token.
If the provider refuses the JWT, the call returns `retry`.

For Google, give the service account key file to `wamn connection write`.
The CLI sets `auth_type`, `issuer`, `token_url`, `token_authority`, `key_id`, `algorithm` and the credential from the file.
Do not set these fields in the request file, and do not give `--credential-file`.
Put the scopes in the request file.

```json
{
  "project":"example","env":"dev","name":"sheets",
  "integration_type":"http",
  "parameters":{
    "primary-authority":"https://sheets.googleapis.com",
    "tls-verification":"verify-authority",
    "auth":{"scopes":["https://www.googleapis.com/auth/spreadsheets"]}
  },
  "log_level":"info","log_payload":false
}
```

```sh
chmod 600 /private/google-key.json
wamn connection write --file sheets.json --google-key-file /private/google-key.json
```

To replace the key, run the same command with the new key file.
`set-credential` does not take `--google-key-file`.

### BigQuery

The package can send SQL statements to the BigQuery REST API. The service account needs two roles:
`roles/bigquery.jobUser` on the Google Cloud project and `roles/bigquery.dataEditor` on the dataset.
Write the connection with `--google-key-file` as above, with this authority and scope.

```json
{
  "project":"example","env":"dev","name":"bigquery",
  "integration_type":"http",
  "parameters":{
    "primary-authority":"https://bigquery.googleapis.com",
    "tls-verification":"verify-authority",
    "auth":{"scopes":["https://www.googleapis.com/auth/bigquery"]}
  },
  "log_level":"info","log_payload":false
}
```

Send each statement with POST to `/bigquery/v2/projects/<project>/queries`.
Set `useLegacySql` to false. Give values as query parameters and not inside the SQL text.

```json
[{"request_id":"parts-1","value":{"method":"POST","path":"/bigquery/v2/projects/my-project/queries","headers":[],"body":{
  "query":"SELECT id, name FROM `my-project.my_dataset.part` WHERE id = @id",
  "useLegacySql":false,
  "maxResults":1000,
  "parameterMode":"NAMED",
  "queryParameters":[{"name":"id","parameterType":{"type":"INT64"},"parameterValue":{"value":"42"}}]
}}}]
```

The rows are in `body.rows`, in the column order of `body.schema.fields`.
Every value arrives as a string, also a number: `{"f":[{"v":"42"},{"v":"Part 42"}]}`.

Read `jobComplete` in every answer. If it is false, the statement can still be running, although the status is 200.
Read the result with GET until `jobComplete` is true.
Take `jobId` and `location` from `jobReference` in the first answer.

```text
/bigquery/v2/projects/my-project/queries/<jobId>?location=<location>&maxResults=1000
```

The host accepts at most 8 MiB in one answer, so set `maxResults` in the first call and in each GET.
If the answer has a `pageToken`, more rows exist. Send the same GET with `&pageToken=<token>`.
A `=` in the token needs no encoding. The last page has no `pageToken`.

For INSERT and other statements that change data, put a unique `requestId` in the body.
If the answer is lost, send the same body with the same `requestId` in a new call.
BigQuery then returns the first job and does not run the statement again.
That repeated answer can have `jobComplete` false, so read the job with GET.
A `requestId` protects a repeat only for a limited time. [Google states the limit](https://cloud.google.com/bigquery/docs/reference/rest/v2/jobs/query#QueryRequest).

The platform does not read `requestId`. It sees only the header `Idempotency-Key`.
Without that header, a POST with a lost answer returns `outcome-unknown`, also for a SELECT.
Use a new `request_id` for the repeat, and keep the `requestId` in the body.

A missing table returns `http_error` with status 404. The answer of Google, with its reason, is in `detail.body`.

## Read connection events

With `log.read` permission, run `wamn logs read`. It calls `log.read` on the control host and prints one JSON object for each event.
Set the time range to cover the call.

```sh
wamn logs read --project example --env dev --app https \
  --start 2026-12-18T10:00:00Z --end 2026-12-18T11:00:00Z --lowest info --row-limit 100 |
  jq 'select(.message == "connection call")'
```

See [outbound HTTP diagnostics](../../../docs/architecture/execution.md#outbound-http-diagnostics) for severity levels and payload visibility.
