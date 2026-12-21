# HTTPS

Build the package with `wamn build packages/integrations/https`.

## Send a request

Grant the caller `request.send`. POST a list to `/request/send` under the application API base URL.
Use a fresh `request_id` for each new call.

```json
[{"request_id":"items-1","value":{"method":"GET","path":"/items?limit=1","headers":[{"name":"accept","value":"application/json"}],"body":null}}]
```

Use GET, POST, PUT, PATCH or DELETE. Start the path with `/` and include the query there.
A null body omits the body and content type. Other values go as JSON with
`application/json` unless you supply a content type.

A successful result looks like `{"status":200,"headers":{"content-type":"application/json"},"body":[{"id":1}]}`.
Header names are lowercase. Empty bodies return null and non-JSON bodies return strings.
For a status outside 200–299, `upstream_error` carries the status in `detail.observed`.

## Connection

As a project administrator, save this `connection.write` request in `connection.json`.
Replace the example authority with the upstream origin.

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

Pin the connection version and bind `upstream` in `env.yaml`.

```yaml
connections:
  items-api: {version: 1}
projects:
  - name: example
    database: {instances: 1, storage: 2Gi, cpu: 200m, memory: 256Mi}
    apps:
      https:
        connections:
          upstream: items-api
```

## Read connection events

With `log.read` permission, run `wamn logs read`. It calls `log.read` on the control host and prints one JSON object for each event.
Set the time range to cover the call.

```sh
wamn logs read --project example --env dev --app https \
  --start 2026-12-18T10:00:00Z --end 2026-12-18T11:00:00Z --lowest info --row-limit 100 |
  jq 'select(.message == "connection call")'
```

See [outbound HTTP diagnostics](../../../docs/architecture/execution.md#outbound-http-diagnostics) for severity levels and payload visibility.
