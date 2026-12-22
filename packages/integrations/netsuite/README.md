# NetSuite

The NetSuite component uses the `netsuite` connection for every operation.
The package composes `wamn_integration` for its pull checkpoint.

## Operations

The caller needs the grant for that operation.
Send POST requests under the application API base URL.
Put each request's `request_id` and `value` in a list.

```json
[{"request_id":"push-42","value":{"record_type":null,"key":"42","name":"Acme"}}]
```

The host can return a stored result for a repeated request ID.
Use a new `request_id` for each fresh read.
The commands declare `transaction = None`.
The host commits the request claim before it invokes the component, then records the result separately.

| Operation | Path | Example value | NetSuite request |
| --- | --- | --- | --- |
| `record.get` | `/record/get` | `{"record_type":null,"id":"42"}` | GET `/services/rest/record/v1/<type>/<id>` |
| `record.create` | `/record/create` | `{"record_type":null,"external_id":null,"body":{"entityId":"Acme"}}` | POST `/services/rest/record/v1/<type>` |
| `record.update` | `/record/update` | `{"record_type":null,"id":"42","body":{"entityId":"Acme"}}` | PATCH `/services/rest/record/v1/<type>/<id>` |
| `suiteql.query` | `/suiteql/query` | `{"q":"SELECT id, entityid FROM customer ORDER BY id"}` | POST `/services/rest/query/v1/suiteql` |
| `restlet.call` | `/restlet/call` | `{"script":"customscript_example","deploy":"1","body":{"message":"hello"}}` | POST `/app/site/hosting/restlet.nl?script=<script>&deploy=<deploy>` |
| `sync.pull` | `/sync/pull` | `{"last_synced_at":"2026-10-22T12:00:00Z","due":"2026-10-22T12:01:00Z"}` | POST `/services/rest/query/v1/suiteql` |
| `sync.push` | `/sync/push` | `{"record_type":null,"key":"42","name":"Acme"}` | PUT `/services/rest/record/v1/<type>/eid:<key>` |

Use `"record_type":null` to select `customer` for record operations and push.
Set `record_type` to select another type.
For `record.create`, set `external_id` to use PUT with `eid:<external_id>` in the path.
If the host sent a POST or PATCH and lost its answer, the operation returns `outcome-unknown`. The same `request_id` does not send it again.
For `suiteql.query` and `sync.pull`, use a new `request_id`, because they only read.
For `record.create` with a null `external_id`, look for the record in NetSuite first. A new `request_id` can create a second record.
Use the same `external_id` on each attempt to target one record.
The component percent-encodes identifiers in paths and query parameters.
Use path identifiers without slashes, backslashes, or null bytes.
Set the RESTlet script and deployment IDs for your account.

Record, RESTlet, and push results include the server's `status`, `headers`, and `body`.
If the server sends an empty body, the component returns JSON null.
If the server refuses the request, the component returns `http_error` with the status in `detail.observed`.

SuiteQL sends `Prefer: transient` and reads up to 1,000 pages of 1,000 items.
SuiteQL and pull refuse results once the total response bodies exceed 2 MiB.
The component advances the offset until NetSuite returns `hasMore: false`.
The result contains `items` and the connection's `external_system_id`, if present.
The query must contain `ORDER BY id`, in any case.
Keep it as the last clause so that NetSuite uses a stable order across pages.

## Pull and push

Pull reads customer changes from the supplied `last_synced_at` up to `due`.
Read the checkpoint through `wamn-integration:setting/read@0.1.2` before you call pull.
The lower bound is inclusive. The upper bound is exclusive.
Set `last_synced_at` to null to start at `1970-01-01T00:00:00Z`.
Pull converts query bounds to UTC at second precision.
Use a NetSuite account time zone that matches these query bounds.

Pull returns the due time, the bound connection's external system ID, and a list of customer `key` and `name` pairs.
Set an external system on the pull connection.
The deploying application chooses a consumer and gives it the returned ID and rows.
Advance the `last_synced_at` checkpoint only after the consumer accepts the batch.
The private `sync.finish` operation writes that checkpoint through the composed base.
The setting holds an RFC 3339 timestamp as a JSON string.

Push uses the consumer's stable key as the NetSuite external ID.
A retry or a changed name targets the same record.

## Connection

The `netsuite` requirement declares `wamn:connection/http@0.1.0` with `mode = "write"`.
Use `http` as the integration type and `oauth2_client_credentials_jwt` as the authentication type.
The host signs a JWT client assertion, a signed request for a token.
Guests receive neither the private key nor the token.

NetSuite refuses RS256.
Oracle permits PS256, PS384, PS512, ES256, ES384, and ES512.
The generic auth type supports PS256, ES256, and RS256, so select PS256 or ES256 for NetSuite.
NetSuite wants comma-separated scopes, so set `scope_separator` to `","`.
Oracle defines the algorithms, scopes, and JWT claims in [The Request Token Structure](https://docs.oracle.com/en/cloud/saas/netsuite/ns-online-help/section_162790605110.html).
The assertion uses the token endpoint as `aud` and the M2M certificate ID as `kid`.
The host sets `exp` to 300 seconds after `iat`, below Oracle's limit of 60 minutes.
It also sends a random `jti`, an identifier for each assertion.

Use these steps from the repository root.
The control host must already serve the organization, project, and environment.
See [integration administration](../../../docs/operations/deployment.md#project-integrations-and-environment-connections) for its authority requirements.

1. Store the owner-supplied account details in `/private/netsuite/credentials.json`:

   ```json
   {
     "account_id": "1234567-sb1",
     "client_id": "<NetSuite integration client ID>",
     "certificate_id": "<NetSuite M2M certificate ID>",
     "algorithm": "PS256",
     "private_key_file": "/private/netsuite/key.pem"
   }
   ```

   `account_id` is the account hostname label, without a scheme or domain.
   `private_key_file` names the PEM private key for the registered certificate.
   Relative paths resolve from the current directory.
   Restrict access to both files:

   ```sh
   chmod 600 /private/netsuite/credentials.json /private/netsuite/key.pem
   ```

2. Set the control URL, session token, and target project and environment:

   ```sh
   export WAMN_CONTROL_URL='https://mgmt.<org>.<domain>'
   export WAMN_TOKEN='<project-administrator-session-token>'
   NETSUITE_PROJECT=example
   NETSUITE_ENV=dev
   NETSUITE_CREDENTIALS=/private/netsuite/credentials.json
   umask 077
   work=$(mktemp -d /var/tmp/wamn-netsuite-setup.XXXXXX)
   ```

3. Create the connection request with the account host and token endpoint:

   ```sh
   jq --arg project "$NETSUITE_PROJECT" --arg env "$NETSUITE_ENV" '
     ("https://" + .account_id + ".suitetalk.api.netsuite.com") as $origin |
     {project:$project,env:$env,name:"netsuite",integration_type:"http",
      auth_type:"oauth2_client_credentials_jwt",parameters:{
       "primary-authority":$origin,"tls-verification":"verify-authority",
       auth:{client_id:.client_id,token_url:($origin + "/services/rest/auth/oauth2/v1/token"),
         scopes:["rest_webservices"],key_id:.certificate_id,algorithm:.algorithm,scope_separator:","}}}
   ' "$NETSUITE_CREDENTIALS" > "$work/connection.json"
   ```

   `token_url` is `https://<accountID>.suitetalk.api.netsuite.com/services/rest/auth/oauth2/v1/token`.
   `key_id` is the certificate ID from the NetSuite M2M setup.
   For pulls, set `external_system` to the name of a registered external system.
   Oracle also permits `suite_analytics`.

4. Read the private key into a separate credential file:

   ```sh
   key_file=$(jq -er '.private_key_file' "$NETSUITE_CREDENTIALS")
   jq -n --rawfile private_key "$key_file" '{private_key:$private_key}' > "$work/credential.json"
   wamn connection write --file "$work/connection.json" --credential-file "$work/credential.json"
   ```

   The credential shape is `{private_key: PEM}`.
   Do not print the private key or put it in the connection request.

5. For a later key replacement, recreate the credential file from step 4 and run:

   ```sh
   jq -n --arg project "$NETSUITE_PROJECT" --arg env "$NETSUITE_ENV" \
     '{project:$project,env:$env,name:"netsuite"}' > "$work/target.json"
   wamn connection set-credential --file "$work/target.json" --credential-file "$work/credential.json"
   ```

6. Remove the temporary requests and credential after setup:

   ```sh
   rm -rf -- "$work"
   ```

In `env.yaml`, pin the version under the top-level `connections` map.
Bind `netsuite` under the application's `connections` map.

```yaml
connections:
  netsuite:
    version: 1
projects:
  - name: example
    database: {instances: 1, storage: 2Gi, cpu: 200m, memory: 256Mi}
    apps:
      netsuite:
        connections:
          netsuite: netsuite
```

Oracle publishes separate [SuiteTalk and RESTlet authorities](https://docs.oracle.com/en/cloud/saas/netsuite/ns-online-help/chapter_157011836591.html).
If the account calls RESTlets, bind `netsuite` to a host that serves them.
For the NetSuite RESTlet host, set `primary-authority` to `https://<account>.restlets.api.netsuite.com`.
Set `scopes` to `["restlets"]`.
Keep the token endpoint on SuiteTalk.
Set `parameters.auth.token_authority` to `<account>.suitetalk.api.netsuite.com:443` to allow that endpoint.

## Build

Build the base package before NetSuite:

```sh
target/debug/wamn build packages/integrations/wamn_integration packages/integrations/netsuite
```

## Owner-run live calls

Run `cargo xtask netsuite-live` with the credentials JSON from step 1.
The command writes the SuiteTalk connection named `netsuite`.
It calls `record.get` and `suiteql.query` on the deployed component and reports whether each call succeeds.
It uses the `rest_webservices` scope.
It removes its private temporary directory when it returns.

Deploy the component and bind `netsuite` to the `netsuite` connection.
Set `WAMN_CONTROL_URL` and `WAMN_TOKEN` as above.
Use a token with access to both operations.
Put `wamn` on `PATH` or set `WAMN_CTL` to its path.
If the connection has a registered external system, pass its name with `--external-system`.
Pass the application API base URL with `/<project>/<app>/api`.
Put a query that ends with `ORDER BY id` in `/private/netsuite/query.sql`.

```sh
cargo xtask netsuite-live /private/netsuite/credentials.json example dev \
  'https://<app-host>/example/netsuite/api' 42 /private/netsuite/query.sql
```
