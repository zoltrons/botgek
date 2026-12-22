# Contributing

Thank you for your interest in Botgek. The project is MIT-licensed and accepts contributions under the same
license.

## Before you start

- Use **GitHub Issues** for bugs and feature suggestions. For a new platform or a large behavior change, open an
  issue first to discuss the approach.
- **Do not open public issues for vulnerabilities**; use the private path in [SECURITY.md](SECURITY.md).
- Issues can be written in English or Turkish.

## Development environment

Setup, test commands and how to add a platform: [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md).

## Pull requests

1. Pick or open an issue that explains the change.
2. Create a short-lived branch from `main`.
3. Add the change and its tests; update the relevant doc if behavior changes.
4. Run the checks below.
5. Describe in the PR what you changed, why, and how you tested it.

### Checklist

- [ ] `cargo fmt --all --check` passes.
- [ ] `cargo clippy --all-targets --locked -- -D warnings` passes.
- [ ] `cargo test --locked` passes.
- [ ] If the panel changed, `node --check src/web/ui/app.js` and `node --test tests/web-ui.test.cjs` pass.
- [ ] New behavior has a test, or the PR explains why not.
- [ ] User-visible changes are reflected in README/docs.
- [ ] No tokens, cookies, webhook URLs or personal data were added.
- [ ] The commit message follows the convention (`fix(...): …`, `feat(...): …`, `docs: …`).

## Code expectations

- Code, comments, logs and docs are in English. Text shown in Discord is in Turkish.
- Formatting with `rustfmt` and lints with Clippy `-D warnings` are mandatory.
- Aim for 80 lines and 5 parameters per new function. Clippy enforces 140 lines and 7 parameters, counted by
  Clippy, without exceptions, also in tests and build scripts. For other lints limit an exception to the item
  with `#[expect(..., reason = "...")]` and remove it once it is no longer needed.
- When working with AI tools follow the change and verification rules in [AGENTS.md](AGENTS.md).
- Network access must define a timeout, a response size limit and its error behavior.
- Never skip the public address and redirect checks for URLs from user input.
- If you add a dependency, explain the reason and the alternatives in the PR.
- Tests must not connect to social media services; use loopback fixtures.
- Back performance claims with measurements; do not document unmeasured percentages.

## Commit messages

The repository uses a style similar to Conventional Commits:

```text
fix(commands): show the convert command in DMs
feat(card): add the community note to the card
docs: simplify the installation steps
```

The scope (`commands`, `card`, `twitter`, `reddit`, `web`, `ci`, `docs`) names the area the change touches.

## License

By contributing you agree that your contribution is published under the [MIT](LICENSE) license.
