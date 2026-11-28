# Application tests

An application owns its fixtures, expected results, business assertions, and native test crate.
Selected public commands need tests through the real guest, host service, transaction, and authenticated route boundaries.
Private operations use their actual caller or ingress.
See [database tests](database-tests.md) for state and authority observations.

Run the saved-edit case with the application under test. [Local saved-edit case](../operations/running-tests.md#local-saved-edit-acceptance)
It keeps an authenticated mutation through code and SQL edits, and it observes the changed application response.
Invalid SQL must refuse while the previous candidate remains usable.
A schema edit must create a new disposable database with the edited schema and no retained business rows.
The case also requires unchanged system database grants, restored source, and successful cleanup.
Client tests separately establish the state reset after target replacement.

For requested build measurements, complete correctness acceptance first.
Use separate clean worktrees and separate Cargo targets for the starting and changed revisions.
Keep the selected application, package commands, profiles, dependency cache, and build concurrency equivalent.
Measure a full build from an empty target before measuring saved edits with that target populated.
Record application compilation separately from required helper compilation and from the time between saving and serving an edit.
Require the expected authenticated application result and successful cleanup before accepting an edit measurement.
Record the source, tools, machine limits, commands, and sample count without a fixed latency threshold or permanent report requirement.

## Fresh overlay compatibility

An additive base and a breaking combination need a second base that no candidate carries, so they are not cluster cases.

This tests fresh-install compatibility, not an upgrade of an existing database.
The installed-schema observer does not assert production schema-admission enforcement.

## Committed events

Deliver a routable poison event that blocks its handler, followed by an independent valid event.
The materializer acknowledges each event after it admits the run, so the poison retries happen in the workflow queue, not in the broker.
Observe the blocked handler and the result of the valid event within the time bound.
Inspect the actual source, registration, consumer drainage, business state, and resource restoration.
Payload recovery is limited by source retention.
These outcomes require stated recovery assumptions and do not promise immediate progress or platform-wide exactly-once effects.

## Record history

The platform fixture journeys observe stamps and the log through deployed routes.

- The [request path journey](../../tests/journeys/tests/request_path.rs) checks that each caller's identity reaches the row and history stamps.
- The [application route journey](../../tests/journeys/tests/app_routes_kind.rs) checks that overlay inserts inherit actor stamps and that a role without the list permission cannot read the feed.

See [database tests](database-tests.md#record-history) for the fixture rules and limits.

## Operator outcomes

The [web runtime tests](../../web/runtime/test/classification.test.ts) test response outcomes.

Retain these observations through generated and application-owned operator code:

- Identical generation inputs produce byte-identical output.
- Each callable operation has a screen, a not-exposed entry, or a requires-composition entry, and each declared error case has a rendering.
- Missing compatible record-read or revision bindings block submission, and an unbound required read input blocks invocation.
- Exercise all four combinations of required/omittable and nullable/non-null fields.
- Inspect actual outgoing bytes for typed canonicalization and nested row bounds, plus opaque cursors that reset on filter or sort changes.
- Unsupported input types block submission rather than becoming unrestricted text fields.
- Pending submissions block a second submission, and allowed retries preserve the captured command body exactly while rebuilding authorization headers.
- A direct claim-backed route permits captured retry, while a composed route offers refresh with a warning about repeated effects.
- Compare first-attempt authorization refusal with retry refusal after uncertainty, which must retain the captured intent and its uncertainty.
- Confirmed partial completion shows the committed result and failure, spends the submission, and prevents whole-command resubmission.
- Unknown errors, malformed responses, and transport failures do not become editable refusals.
- Target replacement resets data-dependent state and blocks submissions even when generated contracts are unchanged.
- An intact previous target remains usable after failed replacement, while an invalidated target remains unavailable until matching activation succeeds.
- Old-session responses cannot enter a new session, and restarting a pending submission neither resubmits it nor reports server cancellation.

State or revision calls do not promise the original result on replay.
Do not add automatic mutation retries or infer route replay safety from operation names.
