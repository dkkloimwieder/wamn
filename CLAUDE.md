CONCISE OUTPUT ONLY!

# Project Instructions for AI Agents

This file provides instructions and context for AI coding agents working on this project.

[Repository structure](docs/structure.md) defines the architecture and crate boundaries that code reviews enforce.

<!-- BEGIN BEADS INTEGRATION v:1 profile:minimal hash:6cd5cc61 -->
## Beads Issue Tracker

This project uses **bd (beads)** for issue tracking. Run `bd prime` to see full workflow context and commands.

### Quick Reference

```bash
bd ready              # Find available work
bd show <id>          # View issue details
bd update <id> --claim  # Claim work
bd close <id>         # Complete work
```

### Rules

- Use `bd` for ALL task tracking — do NOT use TodoWrite, TaskCreate, or markdown TODO lists
- Run `bd prime` for detailed command reference and session close protocol
- Use `bd remember` for persistent knowledge — do NOT use MEMORY.md files

**Architecture in one line:** issues live in a local Dolt DB; sync uses `refs/dolt/data` on your git remote; `.beads/issues.jsonl` is a passive export. See https://github.com/gastownhall/beads/blob/main/docs/SYNC_CONCEPTS.md for details and anti-patterns.

## Agent Context Profiles

The managed Beads block is task-tracking guidance, not permission to override repository, user, or orchestrator instructions.

- **Conservative (default)**: Use `bd` for task tracking. Do not run git commits, git pushes, or Dolt remote sync unless explicitly asked. At handoff, report changed files, validation, and suggested next commands.
- **Minimal**: Keep tool instruction files as pointers to `bd prime`; use the same conservative git policy unless active instructions say otherwise.
- **Team-maintainer**: Only when the repository explicitly opts in, agents may close beads, run quality tests, commit, and push as part of session close. A current "do not commit" or "do not push" instruction still wins.

## Session Completion

This protocol applies when ending a Beads implementation workflow. It is subordinate to explicit user, repository, and orchestrator instructions.

1. **File issues for remaining work** - Create beads for anything that needs follow-up
2. **Run quality tests** (if code changed) - Tests, linters, builds
3. **Update issue status** - Close finished work, update in-progress items
4. **Handle git/sync by active profile**:
   ```bash
   # Conservative/minimal/default: report status and proposed commands; wait for approval.
   git status

   # Team-maintainer opt-in only, unless current instructions forbid it:
   git pull --rebase
   git push
   git status
   ```
5. **Hand off** - Summarize changes, validation, issue status, and any blocked sync/commit/push step

**Critical rules:**
- Explicit user or orchestrator instructions override this Beads block.
- Do not commit or push without clear authority from the active profile or the current user request.
- If a required sync or push is blocked, stop and report the exact command and error.
<!-- END BEADS INTEGRATION -->

## How we work here

### 1. Think Before Coding
Don't assume. Don't hide confusion. Surface tradeoffs.

Before implementing:
- State your assumptions explicitly. If uncertain, ask.
- If multiple interpretations exist, present them - don't pick silently.
- If a simpler approach exists, say so. Push back when warranted.
- If something is unclear, stop. Name what's confusing. Ask.

### 2. Simplicity First
Minimum code that solves the problem. Nothing speculative.
- No features beyond what was asked.
- No abstractions for single-use code.
- No "flexibility" or "configurability" that wasn't requested.
- No error handling for impossible scenarios.
- If you write 200 lines and it could be 50, rewrite it.

Ask yourself: "Would a senior engineer say this is overcomplicated?" If yes, simplify.

### 3. Surgical Changes
Touch only what you must. Clean up only your own mess.

When editing existing code:
- Don't "improve" adjacent code, comments, or formatting.
- Don't refactor things that aren't broken.
- Match existing style, even if you'd do it differently.
- If you notice unrelated dead code, mention it - don't delete it.

When your changes create orphans:
- Remove imports/variables/functions that YOUR changes made unused.
- Don't remove pre-existing dead code unless asked.

The test: Every changed line should trace directly to the user's request.

Give each part of the code one job and each fact one owner. Derive any other use of that fact from its owner.
Simplify or remove unnecessary code, even if the change spans many files. Keep checks for developer practices out of the runtime.
Edit authored sources and regenerate their outputs with the owning tool.

### 4. Findings

Findings are tracked as beads. File findings with `bd`; do not create a findings document.

A finding **closes on a commit that removes or fixes code — never on a decision that plans to.** Decisions change a finding's *priority*; only commits change its *status*. Questions close on **verified evidence, cited to source.** Every closed row carries its commit hash, bead id, or evidence citation.

Close findings in the commit that carries the finding ID (`fix(R13): ...`).

### Rust
Almost all code here is Rust — consult the `rust-guidelines` skill when writing, reviewing, or refactoring it. At public, persisted, and WIT/wire boundaries, repository-defined WIT-shaped error enums and frozen serialized literals are the controlling contract. Inside implementations, use contextual error structs carrying a type, source, and relevant context, then translate exactly once at the owning boundary. Do not create a parallel wire taxonomy or mechanically retrofit unrelated errors; retrofit existing code only when a named boundary leak requires it or when that owner is already being changed. This targeted project convention overrides conflicting skill guidance.

Memory beats CPU on this platform, and a clone is never free. Borrow or move a value before you clone it. Spell every reference-count increment as `Arc::clone(&x)`.

### Words
Use plain software English in names, comments, commands and documents.
- `kind` is only the Kubernetes tool, a field of a Kubernetes object, or a name that a dependency defines. For a type, say `type`.
- Say `user`, never `human` or `person`.
- Do not use these words as names or jargon: proof, harness, arm, law, receipt, weld, closure, ledger, fence, floor, wall, gate, sweep, spike, wave, rider, mint, shelf, slot, box, cutover, lane, and inventory. A term of Rust, of PostgreSQL or of a dependency keeps its name, for example a Rust closure or a replication slot.
- An application's domain terms keep their names: inventory, ledger, posting.
- Never use warehouse terms to name platform mechanisms.
- When you edit a file, replace these words in the names and comments of that file. A stored or wire name changes only when an instruction names it.

## Repository structure

Read [README.md](README.md) to locate applications, workspaces, services, libraries, and tests.
Read [docs/architecture/overview.md](docs/architecture/overview.md) for the current architecture and its contracts.
Use Beads and Git for work status.

## Build and test

Use [running tests](docs/operations/running-tests.md) for test commands, required inputs, result storage, and cleanup.
Read [building](docs/operations/building.md) for artifact commands and [deployment](docs/operations/deployment.md) for deployed environments.
Unit tests use no services. Mark service tests `#[ignore]` and use real services through product library code. Test the cluster-only host contracts through journeys on kind. Observe stored state with a read-only login. Keep edge service tests independent of Kubernetes.
Build fixture applications once before the test run. Fail a test if its input is missing. Use a separate Postgres or NATS container for each test that needs one. Use the production image digest and the shared test helper. Do not use a shared server, test locks, or `#[sqlx::test]`. Pause Tokio time for timing tests.
Keep shared helpers in `wamn-test-infrastructure`. A helper for a single crate belongs in its `tests/common/`. Keep grant refusals in `wamn-grant-tests`. Do not define a `test-util` feature in a workspace crate. Use Tokio's `test-util` feature for paused-clock tests.
Build debug artifacts by default with `cargo build` or `cargo test`.
Use `--release` only when the selected test needs release artifacts.
The deployed host uses the Docker image target `--target host`.
A journey test drives the product's own deploy path, which is the `wamn` commands and control routes that clients use, and it asserts the end state.
Test code that does again what the product does is deleted, not fixed or hardened.
If the product cannot drive a step that a journey needs, that is a product gap: file it as a bead against the deploy routes (Track 2), and do not compensate in test code.

If a change affects a name, namespace, address, or wire field, update every journey that reads it. Reviewers check those consumers.
In journeys, use the product naming functions for Kubernetes namespaces and object names.
Run a new or changed test tool against a real target before merge.

At epic close, build both workspaces and run Clippy on both. Run the unit and service tests, the unused dependency check, and `cargo xtask build-platform`.
Apply the schema to a fresh local PostgreSQL instance.
Before a kind install, build the platform images and run preflight with the required resource types installed.
Make sure that every rendered image resolves. Run each rendered WAMN container command with `--help`. Make sure that server-side dry run accepts the objects.
At epic close, smoke-test platform install, org creation, environment apply, and application deploy on kind. Call the application and control through web.
Make sure that a pod in one org cannot reach a host or PostgreSQL pod in another org. Collect every pod failure at the failed step before stopping.
Get explicit owner approval before running on kind or another cluster.
[Kind runs](docs/testing/strategy.md#kind-runs) says which journeys a kind run covers and when a change gets one.
For a wasmCloud chart update, render the platform and environment charts with the old and new versions and the same values. Review the object changes before merge.

### Test rules

Make sure that every test you write or rewrite follows all five rules before you push, and state in the push report which rules the diff touched. No diff that violates one merges.

1. Test a contract once, at the lowest tier that can observe it; a kind or live test asserts only the state its cluster or server alone shows.
2. Assert text, a count or a whole document only when that text, count or document is itself the contract. Corollary: derive the asserted set from the artifact under test — never hand-pin a roster of names the artifact can enumerate. A pinned roster is a change detector, and a new member it misses is an unverified consumer.
3. Do not test a test helper: no fabricated-failure cases for validators, no pinned diagnostics.
4. An `#[ignore]` only for a prerequisite the target's tier does not supply; a target sits in the tier of its strongest resource.
5. A failed acceptance run is answered with a product fix and the test that catches the defect — never with only an updated expected list, title or message.

## Standing repository rules

Epics may run in parallel when they share no files and no migration. Each running epic is targeted into issues; the epics not yet started in the owning plan are direction, not work, and have no issues. Merges to `main` are serial. Migration numbers are assigned at merge, not in the branch. Before merge, a branch runs every live test target that touches its files. The merge run happens once, after review is settled (see [the testing strategy](docs/testing/strategy.md#when-to-run-which-tests)). The per-merge live-target list comes from `cargo xtask test-changes` against the branch diff, never from a hand-written list. Every merge run also runs `cargo test --workspace --no-run` in the root workspace and the `packages/` workspace. This catches compile failures from feature combinations that package-by-package tests miss (wamn-79b4s). Exception for a rebase: if the full selection of a branch ran at one head, every failure has an open bead, and the branch is then rebased with no new commits of its own, the pre-merge run is the delta selection. The delta selection is the test targets of the crates that changed between the old and the new base, plus each target that a conflict resolution touched. It never reruns the full selection. If the branch gains new commits after the run, it selects from the green head, as [the testing strategy](docs/testing/strategy.md#when-to-run-which-tests) says. The test of the owning plan is that scoping: an epic must be scopable into fully specified issues from the owning plan alone, each issue naming its files, the owning plan’s invariants it makes true and the owning plan’s tests it runs. If it cannot be, the owning plan is insufficient; the gap is reported with the section that fails to answer, and nothing is guessed.

1. Decide, do not ask. The orchestrator decides any question that does not change a plan invariant, with these defaults: delete over add; one owner per fact; greenfield (refuse old rows, bump formats, no compatibility paths); no new table, column, flag or environment variable unless a rule names it; NULL for dev-only state; literals without a versioned contract change freely. The decision is recorded on the issue. Only a change to an invariant goes to the owner.
2. Findings first. A branch with open review findings starts nothing else.
3. Reports are ten lines or fewer. There are no progress reports: a report comes at merge, at epic close, or with an invariant question.
4. The main checkout is read-only. Every branch works in its own worktree, which is removed at merge. At every worktree start and every merge, `git status --short` on the main checkout is empty; otherwise the orchestrator stops and reports. `git stash` is not used: unfinished work is a WIP commit on the branch. A branch starts with `git submodule update --init --recursive` in its worktree, and the worktree start does it.

CONCISE OUTPUT ONLY!
