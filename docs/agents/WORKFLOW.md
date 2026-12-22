# Agent working guide

Goal: start a task with as little reading as possible. The source has over 50,000 lines and the largest files
exceed 2000. Guessing or rereading files from the top is expensive; the order below avoids it.

Routing table and file map: [MAP.md](MAP.md).

## 1. Reading order

1. **`AGENTS.md`** is loaded automatically; do not read it again.
2. Find the row for your task in **[MAP.md](MAP.md) ─► "Task ─► where to look first"**. It names the starting
   file, doc, search anchor and verify command.
3. Read **only the relevant section of the module doc** (`Invariants`, `When changing`). List the headings with
   `grep -n '^#' docs/modules/<doc>.md`, then `Read` with `offset`/`limit`.
4. **Code outline:** `scripts/outline.sh <file>` prints functions/types with line numbers.
5. **Read the target range:** `Read` with `offset` + `limit` (target line ±60). Read a whole file only if it has
   fewer than 300 lines.
6. **Before editing** check the callers of the function: `scripts/outline.sh --refs <name>`.

Do not skip steps: step 2 usually names the target file and steps 4-5 reduce it to a few hundred tokens.

## 2. Saving tokens

- **Do not read:** `target/`, `Cargo.lock`, all of `docs/` at once, or source files over 1000 lines as a whole.
- **Search first, then read.** The commands below are cheaper than opening a file.
- **Limit the output:** `| head -40`. Use `git grep` so that `target/` stays out of the search.
- **Do not read the same file twice.** Take a wide enough range the first time, then edit.
- **Prefer the docs to the code** for "how does X work?". If they contradict each other the code is right: fix
  the doc.
- **Broad scans** (more than 5 files or an unknown concept) can go to a search subagent: give it the question
  plus the MAP row and ask for `file:line` and one sentence each. Do not use one for 1-3 known files.

## 3. Search recipes

```sh
scripts/outline.sh --tree                  # all source files: line count + purpose
scripts/outline.sh src/settings.rs         # outline of a file with line numbers
scripts/outline.sh --find get_message_settings # where a definition is
scripts/outline.sh --refs BuiltinPost      # which files use it, how often
git grep -n 'SETTINGS_SCHEMA_VERSION' -- 'src/*' 'docs/*'
git grep -n '\.route(' -- src/web/mod.rs   # panel API endpoints
git grep -n 'live_' -- 'src/*.rs'          # live (network) tests
```

The line `@tests A-B (N tests)` in an outline shows where the file's test module is; skip that range when
reading code.

## 4. Change loop

1. Compare the task with "Changes that go together" in MAP: is there a companion file?
2. Make a small, focused edit in the style of the surrounding code.
3. **Verify according to the size of the change:**

   | Change | Command |
   | --- | --- |
   | Text, comment, doc | Nothing to run |
   | Behavior of one module | `cargo fmt --all` + `cargo test --locked <module>` ("Verify" in MAP) |
   | Settings schema, platform, shared pipeline | `cargo fmt --all --check`, `cargo clippy --all-targets --locked -- -D warnings`, `cargo test --locked` |
   | Panel (`web/ui/`) | `node --check src/web/ui/app.js` + `node --test tests/web-ui.test.cjs` |
   | File added/deleted/moved | `scripts/outline.sh --check` |

4. Normal tests use no network. Tests with the `live_` prefix are `#[ignore]` and run only on request
   (`cargo test --locked live_ -- --ignored`). Report a live test that fails because of the network; it is not
   a bug in the code.
5. If behavior changed, update the module doc in the same change.
6. Report what changed, what you ran and what you did not run.

## 5. Common pitfalls in this repository

- **Language:** code, comments, logs, docs and the panel are in English. Text shown **in Discord** (cards,
  command names and descriptions, replies, owner DMs) and the AI prompts are in Turkish. Patterns that read
  Turkish pages (Amazon, Trendyol, Hepsiburada, Steam) and their fixtures stay in the page's language.
- **Error text:** text for users contains no secrets; details go only to the log.
- **Network code:** every new network call defines a timeout, a response size limit and its error behavior. URLs
  from user input go through the `safe_http` rules.
- **Platform modules** know nothing about Discord, settings or card layout; they only return `BuiltinPost`.
- **Settings resolution lives in two places:** `settings.rs` and `web/ui/app.js`. If one changes, so do the
  fixture (`tests/fixtures/settings-resolution.json`) and the other implementation.
- **Budgets are documented:** if you change a time or capacity constant, fix the table in
  `docs/ARCHITECTURE.md`.
- **Commit message:** `fix(commands): …`, `feat(card): …`, `docs: …`.
- **The working tree may be dirty:** do not revert someone else's unfinished change.

## 6. Keeping the docs current

- After adding a source file or module doc, add it to the file map in MAP.md and (for a doc) to the index in
  `docs/modules/README.md`, then run `scripts/outline.sh --check`. It catches files missing from the map, paths
  that no longer exist and docs missing from the index.
- Module docs have fixed headings, see [docs/modules/README.md](../modules/README.md).
