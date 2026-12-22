# Development

## Requirements

| Tool | Version / note |
| --- | --- |
| Rust | `rust-toolchain.toml` pins **1.99.1**; the source needs at least **1.89** (edition 2024). |
| C compiler / linker | Needed on Linux; SQLite is compiled from the bundled source. |
| Node.js | Only for the panel's syntax check and tests. |
| Docker + Compose v2 | Only for running in a container (optional). |

## Running locally

```sh
cp .env.example .env
# set DISCORD_TOKEN and (for the panel) ADMIN_TOKEN
cargo run --locked
```

`cargo run --locked -- --version` prints version, git SHA, build date, target and tag, embedded by `build.rs`;
`--help` prints the usage.

## Tests

```sh
cargo fmt --all --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked

node --check src/web/ui/app.js
node --check src/web/ui/login.js
node --test tests/web-ui.test.cjs
```

A normal test run **does not connect to social media services**. Local HTTP tests open fixture servers on
loopback only; file tests use temporary files. The Rust and JavaScript settings tests share the contract
`tests/fixtures/settings-resolution.json`.

The Rust panel tests check the embedded assets and API endpoints with real HTTP requests, and that the panel
calls only API paths defined on the server. The Node tests run the panel's settings resolution and its
save/race behavior in a browser-like context.

### Live tests

Live tests are ignored and run only on purpose:

```sh
cargo test --locked live_ -- --ignored --nocapture
```

They need real upstream access; the Instagram session test also needs a private cookie. A missing prerequisite
or a failed merge is **never reported as a passed test**. Do not pass production secrets to public PR tests.

Performance measurements: [OPERATIONS.md](OPERATIONS.md#measuring-performance).

## Project structure

The file map with the purpose of every file is in [agents/MAP.md](agents/MAP.md); module internals are in
[modules/README.md](modules/README.md).

## Adding a platform

1. `src/converters/parser.rs`: URL patterns, `Platform` variant, canonicalization and spoiler support.
2. `src/converters/builtin/`: platform module with `fetch`.
3. `src/converters/builtin/mod.rs`: `fetch` dispatch and platform key.
4. `src/settings.rs`: module key and role filter.
5. `src/web/ui/` and `settings.json`: panel switches and defaults.
6. Tests: parser unit tests, a loopback fixture if possible, and the panel contract.
7. Docs: `docs/modules/platforms/<platform>.md`, the index in `docs/modules/README.md` and `docs/agents/MAP.md`.

New network access needs a timeout, a response size limit and defined error behavior; for URLs from user input
follow the public address rules in [ARCHITECTURE.md](ARCHITECTURE.md#preview-safety).

## Build profiles

- `profile.dev`: debug info is limited to line tables; backtraces work while `target/` and link times shrink.
- `profile.release`: `opt-level = 3`, thin LTO, 16 codegen units, `strip = true`. Panics unwind: a panic on an
  external response loses only that tokio task, not the whole process.
- Docker builds use `RUSTFLAGS="-C link-arg=-fuse-ld=lld"`.

## Windows

The MSVC toolchain needs the Visual C++ Build Tools and the Windows SDK. With an installed GNU/LLVM toolchain
the same checks run as:

```sh
cargo +stable-x86_64-pc-windows-gnullvm test --locked
```

## Releases

The version comes from `Cargo.toml` and the git tags.

```sh
./release.sh patch
./release.sh minor --push
```

`release.sh` needs a clean working tree, updates `Cargo.toml`/`Cargo.lock`, runs the tests and creates an
annotated tag. In GitHub Actions `release.yml` starts the same flow by hand. Packaging and images:
[OPERATIONS.md](OPERATIONS.md#cicd).

Contribution rules: [CONTRIBUTING.md](../CONTRIBUTING.md).
