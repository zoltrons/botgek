# Security policy

## Supported versions

Security fixes go to the `main` branch and the latest version tag. Older versions get no backports; please use
the current version.

## Reporting a vulnerability

**Do not report vulnerabilities in public issues, discussions or pull requests.**

Use the **Report a vulnerability** form in the repository's **Security** tab. If the form is disabled, contact
`@zoltrons` privately through their GitHub profile.

Please include:

- the affected version or commit,
- the type of problem (authentication bypass, SSRF, XSS, command injection, denial of service, secret leak …),
- steps to reproduce or a proof of concept,
- the possible impact and your suggested fix.

Mask tokens, cookies and personal data. Responses are best effort; keep the details private until a fix is
published.

## Scope

These areas are of particular interest:

- authentication, session and CSRF checks of the admin panel,
- authentication, Origin check and read-only SQL limits of the MCP endpoint,
- SSRF and DNS rebinding protection for URLs from user input,
- XSS, markdown and mention injection in card rendering,
- unauthorized access or data loss in the settings file and its migration,
- checks for Discord webhook impersonation and the delete permission,
- unbounded requests, memory or concurrency that could lead to denial of service.

## Hardening a deployment

- Do not expose the panel directly to the internet; use `127.0.0.1` with an SSH tunnel or HTTPS reverse proxy.
- Set `WEB_SECURE_COOKIE=true` behind HTTPS. The application does not terminate TLS.
- Generate a random secret of at least 32 characters for `ADMIN_TOKEN` (`openssl rand -hex 32`) and rotate it
  regularly.
- Keep `MCP_TOKEN` different from `ADMIN_TOKEN`; the MCP endpoint shares the panel's address, so apply the same
  access restrictions.
- Invite the bot with minimal permissions. Grant **Manage Webhooks** only if you need impersonation.
- Keep `.env` out of Git and restrict its file permissions.
- With `docker compose`, keep the non-root user, the read-only root file system and `cap_drop: ALL`.
- Keep the logs private; conversion logs can contain post URLs.
- Follow the dependency audit (`cargo audit` / `quality.yml`); do not silence RUSTSEC advisories.
- Back up the SQLite and settings files regularly, and not to a public place.
