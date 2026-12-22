# Agent instructions

This file holds the repo configuration consumed by the engineering skills.

## Start here (navigation, minimal tokens)

The source is over 50k lines; do not explore it blind. In this order:

1. [docs/agents/MAP.md](docs/agents/MAP.md): find your task in the "Task ─► where to look first" table. It names the
   starting file, the module doc, a grep anchor, and the narrowest verify command.
2. Read only the relevant section of that module doc (`Invariants`, `When changing`).
3. `scripts/outline.sh <file>` gives a file's item outline with line numbers. Then `Read` with `offset`/`limit`.
   Never read a file over ~1000 lines whole. Other modes: `--tree`, `--find NAME`, `--refs NAME`, `--check`.
4. Working method, search recipes, verify matrix, pitfalls: [docs/agents/WORKFLOW.md](docs/agents/WORKFLOW.md).

If you add, move, or delete a source file or module doc, update MAP.md and run `scripts/outline.sh --check`.

## Agent skills

### Issue tracker

GitHub Issues in `zoltrons/botgek`, driven with the `gh` CLI. See `docs/agents/issue-tracker.md`.

### Triage labels

Default five triage roles, where each label string is the role name. See `docs/agents/triage-labels.md`.

### Domain docs

Single-context: one `GLOSSARY.md` at the repo root, architecture decisions in `docs/adr/`. See `docs/agents/domain.md`.

## Module docs

Per-module internals (files, invariants, change checklists) live in [docs/modules/README.md](docs/modules/README.md).
Read the matching module doc before changing a module.

## Bot MCP server

The bot serves a development/debug MCP server at `/mcp` on the WebUI address, guarded by
`MCP_TOKEN`. Setup, client registration, call examples, tools, and limits: [docs/MCP.md](docs/MCP.md).

## AI-assisted changes

- Write code, comments, logs, docs and the panel in English. Text shown in Discord (cards, command names,
  replies, owner DMs) and the AI prompts stay in Turkish, as do patterns and fixtures of Turkish pages.
- Start with a concrete failure case and the behavior that must remain unchanged. Inspect the
  callers, the relevant module invariants and the existing test before editing.
- Keep one behavioral change per commit. Stage named paths, inspect the staged diff and run
  `git diff --cached --check`. Preserve unrelated edits. Separate formatting and refactors
  from behavior changes when they affect unrelated code.
- Aim for at most 80 Clippy-counted lines and 5 parameters per new function. CI enforces 140
  lines and 7 parameters via `clippy.toml`. Extract a coherent operation when a limit is reached.
  These ceilings also apply to tests and build scripts. No local exceptions are permitted.
  Do not group unrelated arguments or raise thresholds just to pass CI.
- For other lints, keep exceptions local. Prefer `#[expect(clippy::..., reason = "...")]` on the smallest
  item and explain the invariant that requires it. Never disable a lint project-wide to fix a
  single finding. Do not remove assertions, ignore tests or loosen fixtures to get green checks.
- Return or handle production errors explicitly. For a retry, document why replay is safe.
  Never repeat a Discord send with an unknown outcome. Bound queues, external waits and retries.
  Release synchronous locks before awaiting. Keep task guards alive through the final side effect.
- For fixes, add a regression test or record the concrete testing gap. For concurrent changes
  exercise different event orders, cancellation and cleanup. Use deterministic signals in tests.
  Keep live services, production data and credentials out of fixtures and logs.
- Run the narrow test after each change. Before handoff run `cargo fmt --all --check`,
  `cargo clippy --all-targets --locked -- -D warnings`, and `cargo test --locked`. Follow
  CONTRIBUTING.md for panel changes. Report skipped checks and remaining risks explicitly.
