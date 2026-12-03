# Inventory

This app tracks stock by item, location, and status. It records each posting and traces stock through splits and merges.

## Build and deploy

Run `wamn build apps/wamn_inventory`. Follow the [build instructions](../../docs/operations/building.md#wamn-build).
Deploy it as `wamn-inventory` in your project and environment. Follow the [deployment instructions](../../docs/operations/deployment.md#application-and-schema-operations).

## Operations and permissions

Use `wamn-inventory:<model>/<action>` when granting a permission. Use hyphens for underscores in model and action names.
For example, `inventory.open` requires `wamn-inventory:inventory/open`.

| Access | Permission suffixes after `wamn-inventory:` |
|---|---|
| Stock commands | `inventory/open`, `inventory/adjust`, `inventory/move`, `inventory/status-change`, `inventory/split`, `inventory/merge` |
| Stock reads | `inventory/current`, `inventory/history`, `inventory/transaction`, `inventory/trace`, `inventory/get`, `inventory/query` |
| Master data | `get`, `query`, `create`, and `update` for `facility`, `location`, `item`, and `item-revision`. For example, `location/update`. |
| Reference data | `get` and `query` for each lookup and unit model. For example, `unit-of-measure/query`. [Lookup models and units](../../docs/plan/inv-app.md#22-lookups-and-initial-data) |

## Load example data

Use a new installation and an org user with the following permissions. Add `wamn-inventory:` before each suffix.

| Access | Permission suffixes |
|---|---|
| Read lookups | `facility-status/query`, `location-status/query`, `location-type/query`, `item-status/query`, `item-type/query`, `item-revision-status/query`, `unit-of-measure/query`, `inventory-type/query`, `inventory-status/query`, `inv-trx-reason/query` |
| Create master data | `facility/create`, `location/create`, `item/create`, `item-revision/create` |
| Open stock | `inventory/open` |

Set `WAMN_ORG` and `WAMN_EMAIL` to the org name and the user's email.
Set `WAMN_ORIGIN` to the org's HTTPS origin, for example `https://local.wamn.localhost`.
Set `WAMN_APP_URL` to the environment URL ending in `/<project>/wamn-inventory/api`.
Use HTTPS for remote apps. The command accepts HTTP on loopback and `localhost` hosts, including the kind ingress under `wamn.localhost`.
For kind, follow the [local TLS instructions](../../docs/operations/deployment.md#local-access-and-owner-invitation) to trust the local CA.
In Bash, enter the user's password at the silent prompt. The login passes the access token in memory.

```bash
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
WAMN_TOKEN="$WAMN_TOKEN" cargo xtask inventory-example-data --app-url "$WAMN_APP_URL"
unset WAMN_TOKEN
```

The command creates WH01, three locations, two items, and revision A for ITEM001.
It opens 10 EA of ITEM001 in A01 and 5 EA of ITEM002 in B01. A02 starts empty.
It prints the transaction number and both inventory numbers.
The opening posting uses December 3, 2026 at 00:00 UTC as its business time.
If a run stops, use the same app URL to retry within the [write log retention period](../../docs/architecture/data-access.md#the-write-log).
The app returns any results it still has and runs the remaining requests.
After the platform deletes a result, an existing record such as WH01 can cause a duplicate error.
