# Application schema changes

A schema is the structure of the database. A migration changes that structure or its data. A breaking schema change prevents earlier application code from using the database as it expects.

## Plan the change

The deploy worker applies SQL before it upgrades the application. Earlier code can still serve during that upgrade. You decide which earlier versions must work with the migrated schema.

If earlier code must keep serving, make the first migration compatible with both versions. For example, add a column, deploy code that uses it, and remove the old column in a later release. Test earlier code against the migrated schema before you deploy a change that relies on this compatibility.

Rows that a migration writes into a table it creates in the same deploy are not Data change events. To get events for seed rows, seed the table after the deploy, through the application's routes or in a later deploy.

## Capture previous values

To include `old` in update and delete [events](architecture/platform-services.md#events), add a numbered SQL migration to the package and deploy it.
For example, use `ALTER TABLE shop.orders REPLICA IDENTITY FULL;`.
PostgreSQL writes the previous row to its write-ahead log, increasing log volume and event size.
Use `REPLICA IDENTITY DEFAULT` to return to key-only identification.
Both settings require a primary key for capture. A captured table's primary key cannot include generated columns. Deployment refuses `USING INDEX` and `NOTHING`.
Deployment also refuses to capture a table with a parent, which is a [partition or an inherited table](architecture/data-access.md#event-capture). Do not attach a captured table to a parent.

Drop and add a primary key in one migration file.
With `FULL`, let the reader catch up first. It reads the key columns from the current catalog.
With `DEFAULT`, the reader also checks the catalog if the row's `Relation` frame has no key flags.

If you insert a row while the table has no primary key, the reader stops at that row until a key is available.
Add a primary key in a migration. The reader continues if the row contains all the key columns.

## Mark the package version

Use a new `package.version` to mark a breaking schema change. If you use semantic versions, increase the major version, for example from `1.4.2` to `2.0.0`. WAMN treats the version as tag text. The package digest identifies the exact published content.

Keep the original name and contents of each applied migration.
When you publish again under an existing tag, apply the same rule to every migration in that tag.
Include the files in `history/`.
Give each new migration a number higher than every existing number in `migrations/` and `history/`.
A new tag starts a separate publication history. The database still checks its applied migrations when you deploy.

## Recover after a failed deploy

See [Failed deploy recovery](operations/deployment.md#recover-after-a-failed-deploy) and [Rollback and maintenance](operations/deployment.md#rollback-and-maintenance).
