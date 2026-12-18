# commandcode-fleet-proxy

Standalone Rust binary (package `commandcode-fleet-proxy`, CLI binary `commandcode-fleet`) that turns multiple Command Code accounts into:

- **A protocol provider** for Claude Code, Codex, Cursor, Gemini CLI/SDK, Ollama clients, Pi, Continue, Aider and any other Anthropic-, OpenAI-, Gemini- or Ollama-compatible client.
- **A transparent Command Code proxy**: point the Command Code CLI (or another Command Code-speaking client) at the native listener and it believes it is talking to `https://api.commandcode.ai`. Requests are relayed verbatim with credential swapping, route-aware failover and usage accounting.
- **A launcher + dashboard**: `warp` starts a client with the right proxy environment variables (pxpipe-style zero-config wiring), and `GET /` serves a live account/feature/usage dashboard.
- **A usage ledger** that aggregates input/output/cache/reasoning tokens and upstream usage summaries per account.

All modes share the same sticky account pool, failure classifier and state file as the OpenCode and DSH plugins.

See the [root README](../../README.md) for the wider architecture.

## Build & run

```sh
cargo build --release
./target/release/commandcode-fleet --config ~/.config/commandcode-fleet/proxy.json
```

Config file example (`~/.config/commandcode-fleet/proxy.json`):

```json
{
  "base_url": "https://api.commandcode.ai",
  "host": "127.0.0.1",
  "port": 8787,
  "native_host": "127.0.0.1",
  "native_port": 8788,
  "http1": false,
  "features": {
    "anthropic": true,
    "openai": true,
    "gemini": true,
    "ollama": true,
    "native": true,
    "usage": true,
    "usage_poll": false
  },
  "usage_poll_interval_secs": 300,
  "model_map": { "gemini-cli-alias": "your-command-code-model-id" },
  "native_audit": false,
  "accounts": [
    { "id": "main", "label": "Command Code 1", "apiKeyEnv": "COMMANDCODE_API_KEY" },
    { "id": "backup", "label": "Command Code 2", "apiKeyEnv": "COMMANDCODE_API_KEY_2" }
  ]
}
```

Optional client auth: add `"client_token_env": "MY_PROXY_TOKEN"` (or `"client_token": "…"` — env is recommended) to require a bearer/API key/token on every endpoint except `/`, `/healthz` and `/__proxy/healthz`.

Or with no config file: `COMMANDCODE_API_KEYS="key1,key2" commandcode-fleet`.

## Feature switches

Every subsystem can be toggled from config, environment or CLI.

| Feature | Default | What it controls |
|---|---|---|
| `anthropic` | `true` | `POST /v1/messages`, `POST /v1/messages/count_tokens` |
| `openai` | `true` | `POST /v1/chat/completions`, `POST /v1/responses`, `POST /v1/embeddings`, `GET /v1/models`, `GET /v1/models/{model}` |
| `gemini` | `true` | `POST /v1beta/models/{model}:generateContent`, `:streamGenerateContent`, `:countTokens`, `GET /v1beta/models` |
| `ollama` | `true` | `POST /api/chat`, `POST /api/generate`, `/api/embed`, `/api/embeddings`, `/api/show`, `GET /api/tags`, `GET /api/version` |
| `native` | `true` | Native Command Code passthrough listener (`native_port`, default `8788`; `0` disables) |
| `usage` | `true` | Per-account usage ledger and `GET /usage` |
| `usage_poll` | `false` | Background polling of `/v1/usage/summary` per account; surfaced in `GET /usage` |
| `mitm` | `false` | Local CA + HTTPS interception listener on `mitm_port` for hardcoded desktop clients (`0` disables) |
| `all` | — | Convenience alias in `--enable` / `--disable` / env feature lists |

Config: `features.<name>`. Env: `COMMANDCODE_FLEET_FEATURES=openai,gemini,usage` sets the exact enabled set (unlisted features are disabled). CLI: `--enable <list>` / `--disable <list>` apply after config and env.

Disabled protocol groups are not mounted (HTTP 404). Disabling `usage` stops recording and removes `GET /usage`. Disabling `native` (or `--native-port 0`) does not start the second listener. `GET /healthz` stays available on the protocol port. `mitm` is off by default; enabling it also needs a non-zero `mitm_port`.

CLI flags:

```text
--config <path>        Config JSON (default ~/.config/commandcode-fleet/proxy.json)
--state <path>         State JSON (default ~/.cache/commandcode-fleet/proxy/state.json)
--host <host>          Protocol listen host
--port <port>          Protocol listen port (default 8787)
--native-host <host>   Native listen host (defaults to protocol host)
--native-port <port>   Native listen port (default 8788; 0 disables)
--mitm-host <host>     HTTPS interception listen host (defaults to protocol host)
--mitm-port <port>     HTTPS interception listen port (default 0; usually 443 or 8443)
--enable <features>    Comma-separated features to enable
--disable <features>   Comma-separated features to disable
```

Environment: `COMMANDCODE_API_KEYS`, `COMMANDCODE_API_KEY` / `COMMAND_CODE_API_KEY`, `COMMANDCODE_FLEET_PROXY_HOST`, `COMMANDCODE_FLEET_PROXY_PORT`, `COMMANDCODE_FLEET_NATIVE_HOST`, `COMMANDCODE_FLEET_NATIVE_PORT`, `COMMANDCODE_FLEET_MITM_HOST`, `COMMANDCODE_FLEET_MITM_PORT`, `COMMANDCODE_FLEET_FEATURES`, `COMMANDCODE_FLEET_CLIENT_TOKEN`, `COMMANDCODE_FLEET_NATIVE_AUDIT`, `COMMANDCODE_FLEET_EVENTS_LOG`, `COMMANDCODE_FLEET_EVENTS_MAX_BYTES`, `COMMANDCODE_FLEET_STREAM_IDLE_TIMEOUT_SECS`, `COMMANDCODE_FLEET_CLI_VERSION`, `COMMANDCODE_FLEET_USAGE_POLL_INTERVAL_SECS` (default `300`), `COMMANDCODE_FLEET_STATE_DIR`, `XDG_CACHE_HOME`, `XDG_CONFIG_HOME`.

## Endpoints

### Protocol port (default `127.0.0.1:8787`)

| Endpoint | Feature | Upstream | Notes |
|---|---|---|---|
| `GET /` | always | — | Live HTML dashboard (features, account health, usage) |
| `GET /healthz` | always | — | Account health, active account, enabled features (public) |
| `GET /usage` | `usage` | — | Combined per-account usage report |
| `POST /v1/chat/completions` | `openai` | `/provider/v1/chat/completions` | OpenAI Chat Completions (streaming + non-streaming) |
| `POST /v1/responses` | `openai` | `/provider/v1/responses` | OpenAI Responses pass-through |
| `POST /v1/embeddings` | `openai` | `/provider/v1/embeddings` | OpenAI embeddings pass-through (live upstream currently returns 404: route not registered) |
| `GET /v1/models` | `openai` | `/provider/v1/models` | Model catalog; query string forwarded |
| `GET /v1/models/{model}` | `openai` | `/provider/v1/models/{model}` | Single model lookup |
| `POST /v1/messages` | `anthropic` | `/provider/v1/messages` | Anthropic Messages, streaming + non-streaming |
| `POST /v1/messages/count_tokens` | `anthropic` | `/provider/v1/messages/count_tokens` | Claude Code token counting (live upstream currently returns 404: route not registered) |
| `POST /v1beta/models/{model}:generateContent` | `gemini` | `/provider/v1/chat/completions` | Gemini request/response translation |
| `POST /v1beta/models/{model}:streamGenerateContent?alt=sse` | `gemini` | `/provider/v1/chat/completions` | Gemini SSE stream; without `alt=sse` collects chunks into a JSON array |
| `POST /v1beta/models/{model}:countTokens` | `gemini` | — | Local approximate token estimate |
| `GET /v1beta/models` | `gemini` | `/provider/v1/models?view=client` | Gemini `models/{id}` list |
| `POST /api/chat` | `ollama` | `/provider/v1/chat/completions` | Ollama chat (streaming NDJSON or JSON) |
| `POST /api/generate` | `ollama` | `/provider/v1/chat/completions` | Ollama completion endpoint |
| `POST /api/embed`, `/api/embeddings` | `ollama` | `/provider/v1/embeddings` | Ollama embed APIs (new + legacy shape) |
| `POST /api/show` | `ollama` | `/provider/v1/models?view=client` | Ollama model details/capabilities |
| `GET /api/tags` | `ollama` | `/provider/v1/models?view=client` | Ollama model list with richer details |
| `GET /api/version` | `ollama` | — | Proxy version |

Client credentials are ignored and replaced with the selected account key. Forwarded headers: `content-type`, `anthropic-version`, `anthropic-beta`, `openai-beta`, `accept`; query strings are preserved. Failover happens before any response body is streamed. One account is preferred stickily until it hits a quota window, cooldown, auth/plan failure or server error; the request then retries on the next account.

Gemini translation includes contents/system instructions, inline images, function tools/calls/responses, generation config (temperature, top_p, max_tokens, stop, thinking), SSE with `usageMetadata`, and Gemini-shaped errors. Ollama translation maps messages/prompt/options/tools, sniffs image MIME from base64 prefixes, streams NDJSON chunks, reports `prompt_eval_count`/`eval_count`, and returns native Ollama error JSON.

### Native port (default `127.0.0.1:8788`)

Catch-all reverse proxy for Command Code's own wire protocol. Any method, path, query, header and body is forwarded to `base_url + path_and_query`. Hop-by-hop headers are stripped; non-auth routes replace credential headers (`Authorization`, `x-api-key`, `api-key`, `x-goog-api-key`, `anthropic-api-key`, `x-stainless-api-key`, `Cookie`) with `Authorization: Bearer <selected account key>` and drop upstream `Set-Cookie`. Other headers, including `x-command-code-version` and `x-cli-environment`, pass through. `x-proxy-token` is always consumed by the proxy and never forwarded.

| Route class | Examples | Account policy | Failover |
|---|---|---|---|
| Generation | `/alpha/generate`, `/v1/generate`, `/v1/agent/generate`, `/v1/messages`, `/v1/openai`, `/provider/v1/{chat/completions,messages,responses,systemone}` | Sticky pooled | Yes, before streaming; usage recorded |
| Metadata | `/v1/usage/*`, `/v1/whoami`, `/v1/billing/*`, `/v1/ads`, `/v1/wrapped`, `/v1/namespaces`, `/v1/notices`, `/provider/v1/models`, `/provider/v1/notices` | Current account pinned | No rotation |
| Auth | `/auth/*`, `/v1/auth`, `/login*`, `/logout*`, `/callback*`, `/oauth*` | None — original credentials, cookies and `Set-Cookie` forwarded untouched | No |
| Side-effect / telemetry | `/v1/share/*`, `/v1/fingerprint/*`, `/v1/lifecycle-events`, `/v1/telemetry/*`, `/v1/taste/*`, `/v1/artifacts`, `/v1/sandbox/*`, `/v1/web-search`, `/v1/web-fetch` | Current account | No retry/replay |
| Everything else | Any other path | Current account | No retry/replay |

Native health: `GET /__proxy/healthz`. Set `native_audit: true` (or `COMMANDCODE_FLEET_NATIVE_AUDIT=1`) to log every native request method/path → policy, useful for confirming real client route coverage.

Point the Command Code CLI at it (the bundle only honors `COMMANDCODE_API_URL` under sandbox mode):

```sh
COMMANDCODE_SANDBOX=true \
COMMANDCODE_API_URL=http://127.0.0.1:8788 \
COMMANDCODE_API_KEY=dummy \
command-code
```

Or let `warp` set it: `commandcode-fleet warp -- command-code`.

The CLI thinks it talks to `api.commandcode.ai`; generation calls drain pooled accounts, metadata routes stay pinned, auth routes stay untouched, and usage from generation responses is recorded per account.

### HTTPS interception (desktop / hardcoded clients)

For clients that ignore base-URL overrides, enable the built-in TLS interception listener:

```sh
commandcode-fleet ca                      # create/print local CA + trust commands
commandcode-fleet setup command-code-desktop
# add 127.0.0.1 api.commandcode.ai to /etc/hosts and trust the CA above, then:
sudo --preserve-env=COMMANDCODE_API_KEY,COMMANDCODE_API_KEY_2 \
  commandcode-fleet --config ~/.config/commandcode-fleet/proxy.json \
  --state ~/.cache/commandcode-fleet/proxy/state.json --enable mitm --mitm-port 443
```

The listener (`features.mitm` + non-zero `mitm_host:mitm_port`) generates a stable local CA at `~/.cache/commandcode-fleet/proxy/ca/{ca.pem,ca-key.pem}`, mints a leaf cert for `api.commandcode.ai`, `commandcode.ai`, `*.commandcode.ai` (plus `localhost`/`127.0.0.1` for tests), supports HTTP/1.1 and HTTP/2 via ALPN, and feeds decrypted requests through the same native route policy and credential swap. Binding port 443 requires root or a port redirect; trust/hosts changes require admin. For CLI/BYOK clients that honor config, prefer `setup command-code-byok --write` (`~/.commandcode/providers.json`) instead of interception.

## Native launcher (`warp`)

Start the proxy, then launch a client with all proxy environment variables already set:

```sh
commandcode-fleet warp -- claude
commandcode-fleet warp -- codex
commandcode-fleet warp -- gemini
commandcode-fleet warp -- ollama run some-model
commandcode-fleet warp -- command-code
```

`warp` loads the config to resolve listen URLs (override with `--protocol-url` / `--native-url`) and sets:

- `ANTHROPIC_BASE_URL`, `OPENAI_BASE_URL`, `GOOGLE_GEMINI_BASE_URL`, `GOOGLE_GENAI_BASE_URL`, `GEMINI_API_BASE_URL`, `OLLAMA_HOST` → protocol URL
- `COMMANDCODE_SANDBOX=true`, `COMMANDCODE_API_URL` → native URL
- placeholder credentials only when the environment has none (or the configured client token when client auth is enabled)

## Integrations with OpenCode, DSH and other providers

- **OpenCode native provider**: run `commandcode-fleet setup opencode --write` to merge a first-party `provider.commandcode-fleet` entry (OpenAI-compatible `baseURL: http://127.0.0.1:8787/v1`, fetched model catalog, backup of existing config) into `~/.config/opencode/opencode.json` (respects `OPENCODE_CONFIG`; `--file` overrides). Verified with OpenCode 2.5.1 `--standalone models`. Without `--write`, `setup opencode` prints both the native provider and plugin snippets.
- **OpenCode plugin**: add `options.proxyUrl = "http://127.0.0.1:8788"` (or `COMMANDCODE_FLEET_PROXY_URL`) and optional `proxyToken` (`COMMANDCODE_FLEET_CLIENT_TOKEN`). The plugin rewrites Command Code request URLs to the native listener and skips local account rotation; the proxy owns accounts and usage.
- **DSH provider**: set `proxyUrl: http://127.0.0.1:8788` in the plugin config. The adapter sends `/alpha/generate` and catalog scans to the proxy with a placeholder key and disables local failover.
- **Command Code CLI**: point at the native listener via the `COMMANDCODE_SANDBOX`/`COMMANDCODE_API_URL` env vars (`warp` does this), or register a native BYOK provider with `commandcode-fleet setup command-code-byok --write` (merges `provider.commandcode-fleet` into `~/.commandcode/providers.json`, prefixed models available in `/model`).
- **Command Code desktop**: use the HTTPS interception flow above (`ca`, hosts entry, CA trust, `--enable mitm --mitm-port 443`).
- **Third-party apps**: point `ANTHROPIC_BASE_URL` / `OPENAI_BASE_URL` / Gemini / Ollama base URLs at the protocol port, or point any Command Code-shaped client at the native port.

## Usage aggregation

Each successful proxied generation response is parsed for usage:
- OpenAI `usage` (`prompt_tokens`, `completion_tokens`, cached/reasoning details)
- Anthropic `usage` (`input_tokens`, `output_tokens`, `cache_read_input_tokens`)
- Native `/alpha/generate` line-delimited JSON `usage` / `totalUsage` (`inputTokens`, `outputTokens`, `inputTokenDetails`, `outputTokenDetails`)
- Gemini/OpenAI responses routed through the Gemini and Ollama adapters

`GET /usage` shape:

```json
{
  "accounts": [
    {
      "id": "main",
      "label": "Command Code 1",
      "current": true,
      "usage": {
        "requests": 12,
        "input_tokens": 12000,
        "output_tokens": 3400,
        "cache_read_tokens": 800,
        "reasoning_tokens": 150,
        "updated_at_ms": 1800000000000
      },
      "upstream_summary": {
        "fetched_at_ms": 1800000000000,
        "summary": { "...": "raw /v1/usage/summary response" }
      }
    }
  ],
  "totals": {
    "requests": 12,
    "input_tokens": 12000,
    "output_tokens": 3400,
    "cache_read_tokens": 800,
    "reasoning_tokens": 150,
    "updated_at_ms": 1800000000000
  }
}
```

Usage is attributed to the account key that served the request. Because Command Code's own `/v1/usage/summary` is per-credential, the proxy returns its own combined ledger rather than stitching upstream summaries. Enable `features.usage_poll` to fetch `/v1/usage/summary` for every account every `usage_poll_interval_secs` and expose each raw snapshot as `upstream_summary`. Usage writes are batched in memory (every 25 requests or 5 seconds) and flushed on drop/shutdown.

State lives at `~/.cache/commandcode-fleet/proxy/state.json` (override with `--state` or `COMMANDCODE_FLEET_STATE_DIR`). It contains accounts, quota windows, cooldowns, disabled flags and usage totals — never API keys.

## Model mapping

`model_map` maps client-facing model IDs to upstream Command Code model IDs for protocol endpoints (OpenAI/Anthropic/Gemini/Ollama). It applies to the upstream request body and pool selection; native passthrough model IDs are never remapped.

```json
"model_map": {
  "gemini-2.5-pro": "your-command-code-model-id",
  "gpt-4o": "another-command-code-model-id"
}
```

## Point clients at the protocol port

```sh
# Claude Code (posts /v1/messages)
ANTHROPIC_BASE_URL=http://127.0.0.1:8787 ANTHROPIC_API_KEY=dummy claude

# Codex / OpenAI-compatible clients
OPENAI_BASE_URL=http://127.0.0.1:8787/v1 OPENAI_API_KEY=dummy codex

# Gemini SDK / Gemini-compatible clients
# base URL: http://127.0.0.1:8787 (endpoint /v1beta/models/{model}:generateContent)

# Ollama clients
OLLAMA_HOST=http://127.0.0.1:8787 ollama run model-one

# Any of the above through warp:
commandcode-fleet warp -- claude
```

Cursor / custom OpenAI providers: base URL `http://127.0.0.1:8787/v1`, any non-empty API key.

## Client auth

When `client_token` / `client_token_env` / `COMMANDCODE_FLEET_CLIENT_TOKEN` is set, every endpoint except `/`, `/healthz` and `/__proxy/healthz` requires the token in one of:

- `Authorization: Bearer <token>` (or raw token)
- `x-api-key`, `api-key`, `x-goog-api-key`, `anthropic-api-key`, `x-stainless-api-key`
- `x-proxy-token: <token>` (never forwarded upstream)
- query `?key=<token>` / `?token=<token>` / `?api_key=<token>`

The dashboard supports `/?token=<token>` so its usage panel can fetch `/usage`. `warp` automatically passes the token as the child client key and omits it from upstream requests by design (native auth routes still forward the client's own credentials; use `x-proxy-token` when launching manually if login state must be preserved).

## Scope & limitations

- Provider endpoints target Command Code's Provider API (`/provider/v1/...`). Go-plan accounts without Provider API access return `403 upgrade_required` unchanged — use the OpenCode/DSH plugins or point Command Code's own CLI at the native listener (which can relay `/alpha/generate`).
- Embeddings and `messages/count_tokens` require upstream Provider API support; if upstream returns 404/405 the proxy surfaces it unchanged. Gemini `countTokens` is a local approximation.
- Gemini `streamGenerateContent` without `alt=sse` returns a complete JSON array after the upstream finishes rather than an incremental JSON array; `alt=sse` streams incrementally.
- Protocol port binds `127.0.0.1:8787` and native port `127.0.0.1:8788` with **no client authentication** unless `client_token` is configured.
- Streaming is forwarded chunk-by-chunk; mid-stream upstream errors end the client stream (no replay after output).

## Management API, CLI & observability

| Endpoint | Method | Purpose |
|---|---|---|
| `/api/status` | GET | Health/version/features/accounts |
| `/api/accounts` | GET | Account statuses + usage ledger |
| `/api/usage` | GET | Combined usage report |
| `/api/accounts/{id}/use` | POST | Make an account current |
| `/api/accounts/{id}/enable` | POST | Re-enable and clear faults/model blocks |
| `/api/accounts/{id}/disable` | POST | Manually disable an account |
| `/api/accounts/{id}/reset` | POST | Reset one account's faults, quota, cooldowns, model blocks and session bindings |
| `/api/accounts/reset` | POST | Reset all account faults and sessions |
| `/api/reload` | POST | Re-read config/accounts/credentials without restart |
| `/metrics` | GET | Prometheus text metrics (`commandcode_fleet_*`) |

CLI mirrors these (`status`, `accounts`, `usage`, `metrics`, `use|enable|disable|reset <account-id>`), plus `doctor [--live]`, `init [config-path] [--force]`, `setup <opencode|dsh|command-code|claude|codex|gemini|ollama>`, `stats [--file <events.jsonl>] [--json]`, and `warp --auto-start -- <client>`. Management commands accept `--config`, `--url`, and `--token` overrides. `setup` prints the exact OpenCode/DSH snippet or shell exports for a client.

**Events & cost estimates**: when `events_log` is enabled (default), every usage observation appends a JSON line to `events.jsonl` beside the state file (`~/.cache/commandcode-fleet/proxy/events.jsonl`). `commandcode-fleet stats` aggregates by account, model, mode and totals. Add optional `pricing` config to estimate USD cost:

```json
"pricing": {
  "your-model-id": {
    "input_per_million": 1.5,
    "output_per_million": 4.0,
    "cache_read_per_million": 0.15
  }
}
```

Without `cache_read_per_million`, cache reads use the input price. Optional `reasoning_per_million` prices reasoning tokens separately (subtracted from output tokens when provided). Upstream requests include Command Code CLI compatibility headers (`x-command-code-version`, `x-cli-environment`, `x-co-flag`, `user-agent`); override the version with `COMMANDCODE_FLEET_CLI_VERSION` (default `1.74.0`). `events_max_bytes` (default 10 MiB, env `COMMANDCODE_FLEET_EVENTS_MAX_BYTES`, `0` disables) rotates `events.jsonl` to `events.jsonl.1`. Cost is an estimate from token counters and pricing you supply, not a bill.

## Session affinity & model routing

- **Session affinity**: generation requests carrying `x-session-id`, `x-conversation-id`, `x-fleet-session`, `x-session-affinity`, `x-opencode-session`, or JSON `session_id` / `sessionId` / `conversation_id` / `conversationId` / `metadata.session_id` stay pinned to the same healthy account (24h TTL, refreshed on success) even if another account becomes globally current. Failures still fail over and rebind the session to the next account.
- **Per-account model allowlists**: `accounts[].models` (e.g. `["model-a","model-b"]`, `["*"]`; empty = all) filters which accounts can serve a model.
- **Plan-scoped model blocks**: a `403 MODEL_NOT_IN_PLAN` records `blocked_models[model]` on that account instead of disabling the whole account; other models keep using it until reset/enable.

## Protocol edge handling

- Inbound `Content-Encoding: gzip`, `deflate`, or `zstd` request bodies are decoded before parsing/forwarding to protocol endpoints; native passthrough extracts model/session from the decoded copy while forwarding the original wire bytes/headers.
- WebSocket upgrades on protocol endpoints (`Upgrade: websocket`) answer `426 Upgrade Required` with a clear JSON error so clients such as Codex switch to full-context HTTP/SSE.
- `stream_idle_timeout_secs` (default 300; env `COMMANDCODE_FLEET_STREAM_IDLE_TIMEOUT_SECS`) bounds idle upstream reads via the HTTP client read timeout.
- Account credentials can come from `apiKey`, `apiKeyEnv`, `apiKeyFile` (`~/` supported), or auto-discovery from `~/.commandcode/auth.json` when no accounts are configured; with no config file, `COMMAND_CODE_API_KEY` is also accepted as an alias. Env/file/CLI-auth sources are re-resolved per request, so rotated keys apply without a restart. Command Code auth is API-key based (the CLI bundle has no refresh token/OAuth refresh endpoint), so there is no separate session-token refresh flow.
- **Hot reload**: send `SIGHUP` or `POST /api/reload` to re-read config, accounts, model map, client token, pricing, and event settings without restarting. Listen host/port (including `native_*` and `mitm_*`) and feature switches require a restart and are rejected on reload.
- **First-chunk streaming failover**: streaming responses are peeked before being committed to the client; if the first SSE/NDJSON event is an upstream error and no content has been sent, the proxy rotates accounts and retries, replaying buffered bytes on success.
- `GET /usage` includes both per-account totals and a per-model `models` breakdown; `doctor --live` verifies upstream auth, `/provider/v1/models`, and `/v1/usage/summary` for the first configured account.

## Other harness recipes

Any OpenAI/Anthropic/Gemini/Ollama-compatible client can point at the protocol port:

```sh
# Continue / Cline / Roo / Open WebUI (OpenAI-compatible)
# base URL http://127.0.0.1:8787/v1, any non-empty key, model from GET /v1/models

# Aider
OPENAI_BASE_URL=http://127.0.0.1:8787/v1 OPENAI_API_KEY=dummy aider --model openai/your-model-id

# Zed / custom OpenAI provider
# base URL http://127.0.0.1:8787/v1, API key dummy; or ANTHROPIC_BASE_URL for Anthropic models

# LM Studio / vLLM / local gateways
# configure an OpenAI-compatible remote endpoint pointing at http://127.0.0.1:8787/v1
```

## Packaging & ops

- `Dockerfile` (multi-stage Rust build → Debian slim runtime with `ca-certificates`) and `docker-compose.yml` at repo root; mount `~/.config/commandcode-fleet` read-only and `~/.cache/commandcode-fleet` writable, set `COMMANDCODE_API_KEY`/`COMMANDCODE_API_KEY_2`.
- systemd template: `packaging/systemd/commandcode-fleet.service`; launchd template: `packaging/launchd/com.hongkongkiwi.commandcode-fleet.plist`.
- GitHub release workflow publishes tarballs/zip binaries for Linux x86_64, macOS arm64/x86_64 and Windows x86_64, each with a SHA-256 checksum; CI builds the Docker image.
- `npx commandcode-fleet-cli` downloads the matching release binary into `~/.cache/commandcode-fleet/bin`; Homebrew formula template at `packaging/homebrew/commandcode-fleet.rb`.
- `commandcode-fleet init` writes a ready config template; `commandcode-fleet doctor [--live]` checks config/accounts/state/events/CLI-auth/proxy reachability and optionally live upstream auth/catalog/usage.
- `commandcode-fleet ca` creates/prints the local interception CA and trust commands; desktop interception was verified live over HTTP/2 and HTTP/1.1 with `/v1/whoami` credential swapping.
- `setup opencode --write` / `setup command-code-byok --write` write native client provider configs with fetched models and backups; `setup command-code-desktop` prints the interception sequence.
- Dashboard account rows include `use`, `enable`, `disable`, and `reset` actions.

## Tests

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt -- --check
# Optional live endpoint checks against a real Command Code account:
COMMANDCODE_FLEET_LIVE=1 cargo test --test live -- --nocapture
```
