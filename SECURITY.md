# Security Policy

## Supported Versions

| Version | Supported |
| --- | --- |
| `0.1.x` (latest release) | Yes |
| Earlier / untagged commits | No |

## Security & Privacy Guarantees

AGY Observer is local-first and read-only by default:

- **Memory safety:** `#![forbid(unsafe_code)]` is enforced across the workspace and verified on every PR by CI.
- **Read-only source access:** Antigravity local databases under `~/.gemini/` are opened with `?mode=ro` URI mode and never modified.
- **Loopback-only networking:** Language Server RPC calls and the optional Sidecar HTTP server only talk to `127.0.0.1` / `localhost` / `[::1]` and verify `Host` headers plus constant-time `X-Sidecar-Token` authentication.
- **Zero telemetry:** No data is sent to any external server.
- **Redaction:** CSRF tokens, OAuth tokens, API keys, and home paths are redacted (`[REDACTED]`) from diagnostic output and errors.

## Reporting a Vulnerability

Please **do not** open a public GitHub issue for security vulnerabilities.

Instead, report vulnerabilities privately using **GitHub Security Advisories**:

1. Open the repository's **Security** tab → **Advisories** → **Report a vulnerability**.
2. Include a clear description, reproduction steps, affected version/commit, OS, and potential impact.
3. Do not include live credentials, CSRF tokens, or personal session transcripts.

### What to Expect

- Initial acknowledgement within **72 hours**.
- Status update or triage decision within **7 days**.
- Coordinated fix and release before public disclosure whenever possible.
