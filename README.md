# MotoManager API

[![CI](https://github.com/mightea/MotoManager-Api/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/mightea/MotoManager-Api/actions/workflows/ci.yml)
[![Coverage](https://raw.githubusercontent.com/mightea/MotoManager-Api/badges/coverage.svg)](https://github.com/mightea/MotoManager-Api/actions/workflows/ci.yml)

Rust backend for MotoManager — a motorcycle maintenance and management application. Built with [Axum](https://github.com/tokio-rs/axum) and [SQLx](https://github.com/launchbadge/sqlx) against a SQLite database.

## Stack

- **Framework**: Axum 0.8
- **Database**: SQLite via SQLx 0.9 (mix of compile-time `query!`/`query_as!` macros and runtime string queries, camelCase table and column names)
- **Auth**: Passkey (WebAuthn) and Bearer token sessions (`Authorization: Bearer <token>`)
- **Password hashing**: Argon2id (OWASP-recommended parameters)

## Setup

1. Copy the example env file and configure it:
   ```sh
   cp .env.example .env
   ```

2. Edit `.env`:
   ```
   DATABASE_URL=sqlite:./db.sqlite   # path to your SQLite database
   PORT=3001
   ORIGIN=http://localhost:5174      # frontend origin for CORS
   DATA_DIR=./data                   # where uploaded files are stored
   ENABLE_REGISTRATION=false         # false = only the first user can register
   RUST_LOG=info
   MCP_ALLOWED_HOSTS=                # optional Host allowlist for /mcp, see "MCP server"
   BACKEND_URL=http://localhost:3001 # public API base URL (OAuth issuer / MCP resource)
   FIRMWARE_PUBLIC_KEY=              # key moto-monitor firmware must be signed with, see docs/battery-telemetry.md
   CURRENCY_REFRESH_ENABLED=true     # daily exchange-rate refresh (false = manual only)
   ```

3. Build and run:
   ```sh
   cargo run
   ```

4. Enable the git hooks (one-time, per clone):
   ```sh
   git config core.hooksPath .githooks
   ```
   This installs two hooks:
   - `commit-msg` — enforces
     [Conventional Commits](https://www.conventionalcommits.org/) (required for
     `release-please` to pick up changes and cut releases). Commits like
     `feat: …`, `fix: …`, `chore: …` pass; a plain subject is rejected.
   - `pre-commit` — runs `cargo fmt --all -- --check` when a commit touches Rust
     sources, so formatting drift is caught locally instead of failing CI. Fix
     with `cargo fmt --all`; bypass in an emergency with `git commit --no-verify`.

## Testing

The project includes a comprehensive test suite covering unit tests and integration tests for the HTTP layer.

### Run all tests
```sh
cargo test
```

### Linting
```sh
cargo clippy --all-targets --all-features -- -D warnings
```

### Integration Tests
Integration tests use an in-memory SQLite database and isolated `DATA_DIR` for file operations. They are located in the `tests/` directory:
- `tests/motorcycles_test.rs`: motorcycles/issues/maintenance lifecycle, home data, delete-with-history cascade (runs with `foreign_keys` on, matching production).
- `tests/documents_test.rs`: document listing/deletion and private-file access control.
- `tests/issues_test.rs`, `tests/expenses_test.rs`, `tests/locations_test.rs`, `tests/tire_pressure_test.rs`: per-resource CRUD.

The server runs migrations on startup and creates the `data/` and `cache/` directories automatically.

## Authentication

All protected endpoints require an `Authorization` header:

```
Authorization: Bearer <token>
```

The token is returned by authentication endpoints. Sessions expire after 14 days. On logout the session is deleted server-side.

## API Routes

All routes are prefixed with `/api`. Routes marked **auth** require a valid bearer token. Routes marked **admin** additionally require the `admin` role.

### Auth

| Method | Path | Auth | Description |
|--------|------|------|-------------|
| POST | `/api/auth/login` | — | Log in with password, returns `{ user, token }` |
| POST | `/api/auth/logout` | auth | Invalidate the current session |
| POST | `/api/auth/register` | — | Register (first user or `ENABLE_REGISTRATION=true`) |
| GET | `/api/auth/me` | auth | Get the authenticated user |
| GET | `/api/auth/passkey/login-options` | — | Get options for passkey login |
| POST | `/api/auth/passkey/login-verify` | — | Verify passkey login |
| GET | `/api/auth/passkey/register-options` | auth | Get options for passkey registration |
| POST | `/api/auth/passkey/register-verify` | auth | Verify passkey registration |

### Motorcycles

| Method | Path | Auth | Description |
|--------|------|------|-------------|
| GET | `/api/motorcycles` | auth | List user's motorcycles |
| POST | `/api/motorcycles` | auth | Create a motorcycle (multipart) |
| GET | `/api/motorcycles/{id}` | auth | Get a motorcycle details |
| PUT | `/api/motorcycles/{id}` | auth | Update a motorcycle (multipart) |
| DELETE | `/api/motorcycles/{id}` | auth | Delete a motorcycle |

### Maintenance Records

| Method | Path | Auth | Description |
|--------|------|------|-------------|
| GET | `/api/motorcycles/{id}/maintenance` | auth | List maintenance records |
| POST | `/api/motorcycles/{id}/maintenance` | auth | Create a maintenance record |
| PUT | `/api/motorcycles/{id}/maintenance/{mid}` | auth | Update a maintenance record |
| DELETE | `/api/motorcycles/{id}/maintenance/{mid}` | auth | Delete a maintenance record |

### Issues

| Method | Path | Auth | Description |
|--------|------|------|-------------|
| GET | `/api/motorcycles/{id}/issues` | auth | List issues |
| POST | `/api/motorcycles/{id}/issues` | auth | Create an issue |
| PUT | `/api/motorcycles/{id}/issues/{issue_id}` | auth | Update an issue |
| DELETE | `/api/motorcycles/{id}/issues/{issue_id}` | auth | Delete an issue |

### Torque Specs

| Method | Path | Auth | Description |
|--------|------|------|-------------|
| GET | `/api/motorcycles/{id}/torque-specs` | auth | List torque specs |
| POST | `/api/motorcycles/{id}/torque-specs` | auth | Create a torque spec |
| POST | `/api/motorcycles/{id}/torque-specs/import` | auth | Import specs from another motorcycle |
| PUT | `/api/motorcycles/{id}/torque-specs/{tid}` | auth | Update a torque spec |
| DELETE | `/api/motorcycles/{id}/torque-specs/{tid}` | auth | Delete a torque spec |

### Previous Owners

| Method | Path | Auth | Description |
|--------|------|------|-------------|
| GET | `/api/motorcycles/{id}/previous-owners` | auth | List previous owners |
| POST | `/api/motorcycles/{id}/previous-owners` | auth | Add a previous owner |
| PUT | `/api/motorcycles/{id}/previous-owners/{oid}` | auth | Update a previous owner |
| DELETE | `/api/motorcycles/{id}/previous-owners/{oid}` | auth | Delete a previous owner |

### Documents

| Method | Path | Auth | Description |
|--------|------|------|-------------|
| GET | `/api/documents` | auth | List documents |
| POST | `/api/documents` | auth | Upload a document (multipart) |
| PUT | `/api/documents/{doc_id}` | auth | Update a document |
| DELETE | `/api/documents/{doc_id}` | auth | Delete a document |

### Locations

| Method | Path | Auth | Description |
|--------|------|------|-------------|
| GET | `/api/locations` | auth | List locations |
| POST | `/api/locations` | auth | Create a location |
| PUT | `/api/locations/{lid}` | auth | Update a location |
| DELETE | `/api/locations/{lid}` | auth | Delete a location |

### Settings

| Method | Path | Auth | Description |
|--------|------|------|-------------|
| GET | `/api/settings` | auth | Get user settings |
| PUT | `/api/settings` | auth | Update user settings |
| POST | `/api/settings/change-password` | auth | Change password |
| GET | `/api/settings/authenticators` | auth | List registered passkeys |
| DELETE | `/api/settings/authenticators/{id}` | auth | Delete a passkey |
| GET | `/api/settings/api-tokens` | auth | List the user's active API tokens (MCP) |
| POST | `/api/settings/api-tokens` | auth, not impersonated | Create an API token; the secret is returned once |
| DELETE | `/api/settings/api-tokens/{id}` | auth, not impersonated | Revoke an API token |
| GET | `/api/settings/mcp-audit?limit=` | auth | Recent MCP tool calls made with the user's tokens |

### Admin

| Method | Path | Auth | Description |
|--------|------|------|-------------|
| GET | `/api/admin/users` | admin | List all users |
| POST | `/api/admin/users` | admin | Create a user |
| PUT | `/api/admin/users/{uid}` | admin | Update a user |
| DELETE | `/api/admin/users/{uid}` | admin | Delete a user |
| GET | `/api/admin/currencies` | admin | List currencies |
| POST | `/api/admin/currencies` | admin | Add a currency |
| PUT | `/api/admin/currencies/{cid}` | admin | Update a currency |
| DELETE | `/api/admin/currencies/{cid}` | admin | Delete a currency |
| POST | `/api/admin/regenerate-previews` | admin | Regenerate all image/PDF previews |

### Public / Common

| Method | Path | Auth | Description |
|--------|------|------|-------------|
| GET | `/api/currencies` | — | List currencies |
| GET | `/api/stats` | auth | App statistics |
| GET | `/api/home` | auth | Home dashboard data |
| GET | `/api/health` | — | Health check |

### Battery telemetry

Readings from moto-monitor boards, posted by a relay (Home Assistant with a telemetry token, the iOS app with its session, later an ESP32 gateway). See [`docs/battery-telemetry.md`](docs/battery-telemetry.md).

| Method | Path | Description |
|--------|------|-------------|
| POST | `/api/telemetry/battery` | Store readings (telemetry token or session) |
| GET | `/api/battery-monitors` | Monitors with their latest reading |
| PUT / DELETE | `/api/battery-monitors/{id}` | Assign, rename or delete a monitor |
| GET | `/api/motorcycles/{id}/battery` | Monitor, latest reading, history and events of a bike |
| GET / POST | `/api/settings/telemetry-tokens` | List or create relay tokens |
| DELETE | `/api/settings/telemetry-tokens/{id}` | Revoke a relay token |
| GET / POST | `/api/battery-firmware` | List or (admin) upload moto-monitor firmware |
| PUT / DELETE | `/api/battery-firmware/{id}` | Publish, withdraw, describe or delete firmware (admin) |
| GET | `/api/battery-firmware/{id}/download` | Download a firmware image |
| GET | `/api/battery-firmware/installations` | Which firmware the boards of all users run (admin) |
| PUT | `/api/motorcycles/{id}/battery/firmware` | Report the firmware of a bike's board |

### MCP server

`POST /mcp` is a [Model Context Protocol](https://modelcontextprotocol.io) server
(Streamable HTTP, stateless) that lets AI clients such as Claude Code, Claude
Desktop or the Claude API's MCP connector read and write a user's own garage
data. It is implemented in `src/mcp/` on top of the same handlers the apps use.

- **Auth**: a personal API token (`mm_…`, created under Settings) sent as
  `Authorization: Bearer`. Session tokens are not accepted on `/mcp`, and API
  tokens are not accepted on `/api/*`.
- **User-level by default**: every tool runs as the token's user through the normal
  ownership checks. An admin's token sees exactly their own data.
  Impersonation sessions cannot create or revoke tokens.
- **Firmware access** (the only admin function): an admin can tick "Monitor-Firmware
  verwalten" when creating a write token or on the OAuth consent page. Such a
  token also gets `list_firmware`, `list_firmware_installations`, `start_firmware_upload`,
  `update_firmware_notes`, `publish_firmware`, `withdraw_firmware` and
  `delete_firmware_draft`, for as long as its user is an admin. Other tokens
  neither see nor can call them. Uploads are drafts until published.
- **Scopes**: `read` tokens can call only tools annotated `readOnlyHint`;
  `write` tokens can additionally call the write tools: the additive ones
  (log maintenance/fuel, create issue, update issue status, add expense,
  create part, add stock, consume part) and the master-data ones (create and
  update motorcycle incl. marking it sold; add, update and reorder previous
  owners). Updates change only the fields passed. Nothing deletes
  user data.
- **Validation**: dates must be `YYYY-MM-DD`, numbers are range-checked,
  enumerations and currencies are validated against the configured values,
  text is trimmed and length-capped, unknown arguments are rejected. An
  optional `idempotency_key` makes retried writes safe.
- **Audit**: every call is written to `mcpAuditLog` (90-day retention) and
  visible via `GET /api/settings/mcp-audit`.
- **Config**: `MCP_ALLOWED_HOSTS` (comma-separated `host` or `host:port`)
  enables the transport's `Host` header check; unset/empty disables it, which
  is fine because the token middleware already rejects unauthenticated
  requests before they reach the MCP layer.

Connect Claude Code with a personal token:

```sh
claude mcp add --transport http motomanager https://moto-api.example.com/mcp \
  --header "Authorization: Bearer mm_…"
```

#### OAuth 2.1 (claude.ai, Claude Desktop, mobile connectors)

Connector-style clients cannot be handed a pasted token, so the API is also an
OAuth 2.1 authorization server for its own `/mcp` resource (`src/oauth/`).
Pointing such a client at `https://moto-api.example.com/mcp` is enough: it
discovers the flow from the `WWW-Authenticate` challenge and the metadata
documents, registers itself, and sends the user to the webapp's consent page.

Connect Claude Desktop, claude.ai or the Claude mobile apps (one connection
per Claude account covers all of them):

1. In Claude open **Settings → Connectors → Add custom connector**.
2. Enter a name (e.g. "MotoManager") and `https://moto-api.example.com/mcp`
   as the URL; leave the OAuth client ID and secret empty.
3. Click **Connect**. The MotoManager webapp opens: sign in, pick *read* or
   *read & write*, and allow access.
4. Enable the connector in a chat. The grant appears under Settings →
   API tokens in the webapp and iOS app and can be revoked there.

| Method | Path | Description |
|--------|------|-------------|
| GET | `/.well-known/oauth-protected-resource[/mcp]` | Protected resource metadata (RFC 9728) |
| GET | `/.well-known/oauth-authorization-server` | Authorization server metadata (RFC 8414) |
| POST | `/oauth/register` | Dynamic client registration (RFC 7591); public PKCE clients or `client_secret_post`/`client_secret_basic` |
| GET | `/oauth/authorize` | Validates the request and forwards to `<ORIGIN>/oauth/consent` |
| GET/POST | `/api/oauth/consent` | Session-authenticated consent exchange used by the webapp page (impersonation sessions are refused) |
| POST | `/oauth/token` | `authorization_code` (PKCE S256 required) and `refresh_token` grants |
| POST | `/oauth/revoke` | Ends a grant (RFC 7009) |

- Grants are rows in `apiTokens` with `kind = "oauth"` and the client's
  registered name, so they appear in the token list of both apps and can be
  revoked there. The user picks the scope (`read`/`write`) on the consent
  screen regardless of what the client asked for.
- Access tokens live one hour; refresh tokens rotate on every use and expire
  after 90 days of inactivity. A replayed refresh token or authorization code
  revokes the grant. Re-authorizing a client replaces its previous grant.
- Redirect URIs are matched exactly and must be `https`, a loopback `http`
  address, or a custom native-app scheme. Registrations that never lead to a
  grant are pruned after 24 hours; the mutable endpoints share the login
  rate limiter.
- `BACKEND_URL` must be the API's public base URL (issuer and resource
  identifier, e.g. `https://moto-api.example.com`) — the same value the
  webapp is given; `PUBLIC_URL` is accepted as an alias. `ORIGIN` must be
  the webapp origin hosting the consent page.

### File Serving

| Method | Path | Auth | Description |
|--------|------|------|-------------|
| GET | `/images/{filename}` | — | Serve a motorcycle image |
| GET | `/documents/{filename}` | — | Serve a document file |
| GET | `/previews/{filename}` | — | Serve a document preview |
