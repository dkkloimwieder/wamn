# Issue tracker

Track issues, dependencies, and delivery milestones in one WAMN project.
Link shared specifications as documents and record review evidence in comments.

## Build and deploy

Run `wamn build packages/apps/wamn_issue_tracker`.
If you change the SQL, set `DATABASE_URL` to a superuser URL for the [pinned PostgreSQL version](../../../deploy/charts/infrastructure/postgres-image).
Run `wamn build --refresh-describe packages/apps/wamn_issue_tracker` to refresh the build evidence.
Follow the [build instructions](../../../docs/operations/building.md#wamn-build).

Run `cargo xtask platform-ui-openapi` before you build the web client.
Run `pnpm install` at the repository root before the web build.
Set up registry access before you build and publish the web artifact. [Web client build](../../../docs/operations/web-upload.md#build-and-push)

```bash
wamn web build --package packages/apps/wamn_issue_tracker
wamn web push --package packages/apps/wamn_issue_tracker
```

Set `WEB_DIGEST` to the digest from `wamn web push`.
Set `WEB_BUCKET` to the environment's web bucket URL. [Package clients](../../../docs/operations/web-upload.md#package-clients)

```bash
wamn web upload --web "$WEB_DIGEST" --bucket "$WEB_BUCKET"
```

In the environment file, set `client.package` to `wamn_issue_tracker` and `client.web` to the uploaded digest.
If the project environment is new, provision and apply it before you create the file store connection. [Environment setup](../../../docs/operations/deployment.md#application-and-schema-operations)
Save this request as `tracker-files.json`.
Replace the project, environment, bucket, and prefix with your values.

```json
{
  "project": "fixture",
  "env": "dev",
  "name": "tracker-files",
  "integration_type": "gcs",
  "auth_type": "none",
  "parameters": {
    "provider": "gcs",
    "container": "example-tracker-files",
    "prefix": "files"
  }
}
```

With `none`, the GCS client uses the host pod's Google Cloud identity and takes no credential.
Give that identity access to the bucket. [Google Cloud deployment](../../../docs/operations/gcp.md)
To use a service account of the client instead, see [connection setup](../../../docs/operations/deployment.md#project-integrations-and-environment-connections).

```bash
wamn connection write --file tracker-files.json
```

In `env.yaml`, pin the version of `tracker-files` and bind it to the app's `files` alias.

```yaml
connections:
  tracker-files:
    version: 1
projects:
  - name: fixture
    database: {instances: 1, storage: 2Gi, cpu: 200m, memory: 256Mi}
    apps:
      wamn-issue-tracker:
        connections:
          files: tracker-files
```

Apply the environment file before you deploy to a non-disposable environment. [Deployment instructions](../../../docs/operations/deployment.md#application-and-schema-operations)

```bash
wamn env apply --env env.yaml
wamn deploy packages/apps/wamn_issue_tracker --app wamn-issue-tracker --env env.yaml
```

## Operations and permissions

[Sign in](../../../docs/operations/deployment.md#user-roles) as an org admin or a project admin of the target environment.
Set `PROJECT` to the project name in `env.yaml`.
[Grant membership](../../../docs/operations/deployment.md#project-environment-membership) before you assign a role.
Set `PRINCIPAL_ID` to the user's principal UUID.

```bash
wamn grant-project-env-membership --project "$PROJECT" --env env.yaml --principal-id "$PRINCIPAL_ID"
wamn list-role-users --project "$PROJECT" --env env.yaml
wamn list-roles --project "$PROJECT" --env env.yaml
```

Create each role once. This example grants one permission to `tracker-editor`.
Repeat the grant for each reference in the table, including the read permissions.

```bash
wamn create-role --project "$PROJECT" --env env.yaml --role tracker-editor
wamn grant-permission --project "$PROJECT" --env env.yaml --role tracker-editor --operation wamn-issue-tracker:issue/add-dependency
wamn list-permissions --project "$PROJECT" --env env.yaml --role tracker-editor
wamn grant-role --project "$PROJECT" --env env.yaml --role tracker-editor --user-id "$PRINCIPAL_ID"
```

The `issue.files` operation lists attached files at `GET /issue/file-list`.
Assigning an issue to a user grants no permission.

| Role | Access | Permission references |
|---|---|---|
| `tracker-reader` | Issue reads | `wamn-issue-tracker:` plus each of `issue/get`, `issue/list`, `issue/ancestors`, `issue/blocker-summary`, `issue/documents`, `issue/files` |
| `tracker-reader` | Document and comment reads | `wamn-issue-tracker:` plus each of `document/get`, `document/query`, `document/issues`, `issue-comment/get`, `issue-comment/query` |
| `tracker-reader` | Lookup reads | `wamn-issue-tracker:` plus `get` and `query` for each of `issue-type`, `issue-status`, and `issue-priority` |
| `tracker-reader` | User lookup and file reads | `wamn-control:user/lookup`, `wamn-control:file/get`, `wamn-control:file/lookup` |
| `tracker-editor` | Reads | All `tracker-reader` permissions |
| `tracker-editor` | Issue commands | `wamn-issue-tracker:` plus each of `issue/open`, `issue/edit`, `issue/status-change`, `issue/reorder`, `issue/add-dependency`, `issue/remove-dependency`, `issue/link-document`, `issue/unlink-document`, `issue/attach-file`, `issue/detach-file` |
| `tracker-editor` | Document and comment writes | `wamn-issue-tracker:` plus each of `document/create`, `document/update`, `issue-comment/create`, `issue-comment/update` |
| `tracker-editor` | File writes | `wamn-control:file/put`, `wamn-control:file/delete` |

## Load example data

Use a new installation and an org user with the `tracker-editor` role.
Set `WAMN_ORG` to the org name and `WAMN_EMAIL` to the user's email.
Set `WAMN_ORIGIN` to the org's HTTPS origin.
Set `WAMN_APP_URL` to the environment URL that ends in `/<project>/wamn-issue-tracker/api`.
Use HTTPS for remote apps. The command also accepts HTTP on loopback and `localhost` hosts.
If you use kind, trust the local CA. [Local TLS instructions](../../../docs/operations/deployment.md#local-access-and-owner-invitation)
In Bash, enter the user's password at the silent prompt.

```bash
(
  set +x
  IFS= read -rs -p 'Org password: ' WAMN_PASSWORD
  WAMN_TOKEN=$(
    printf '%s\n' "$WAMN_PASSWORD" |
      jq -R --arg email "$WAMN_EMAIL" --arg aud "urn:wamn:org:$WAMN_ORG" \
        '{email: $email, password: ., aud: $aud}' |
      curl -fsS --proto '=https' -H "Origin: $WAMN_ORIGIN" -H 'Content-Type: application/json' \
        -D - -o /dev/null --data-binary @- "$WAMN_ORIGIN/password/session" |
      sed -nE 's/^[Ss]et-[Cc]ookie: __Host-wamn-session=([^;]+);.*/\1/p'
  )
  unset WAMN_PASSWORD
  WAMN_TOKEN="$WAMN_TOKEN" cargo xtask tracker-example-data --app-url "$WAMN_APP_URL"
)
```

The command creates the Inventory MVP milestone, its work items, and three linked documents.
Both features block the milestone. The schema task blocks implementation, and implementation and the depletion bug block verification.
The command prints the milestone number. [Inventory example](../../../docs/plan/tracker.md#11-inventory-example)

If a run stops, use the same app URL and user to retry within the [write log retention period](../../../docs/architecture/data-access.md#the-write-log).
The app returns saved results and runs the remaining requests.
