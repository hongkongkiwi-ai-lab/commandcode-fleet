# commandcode-fleet

[![CI](https://github.com/hongkongkiwi-ai-lab/commandcode-fleet/actions/workflows/ci.yml/badge.svg)](https://github.com/hongkongkiwi-ai-lab/commandcode-fleet/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](./LICENSE)
[![OpenCode 2.x](https://img.shields.io/badge/OpenCode-2.x-111111)](https://opencode.ai)
[![DeepSeek Harness](https://img.shields.io/badge/DSH-0.2.x%20%7C%200.3.x-4d6bfe)](https://github.com/jiesou/dsh-commandcode-go-provider)
[![Rust](https://img.shields.io/badge/proxy-Rust-orange)](./packages/proxy)

**Use every Command Code account you pay for — sticky automatic failover across accounts for OpenCode, DeepSeek Harness (DSH), Command Code's own CLI, and any Anthropic/OpenAI/Gemini/Ollama-compatible client.**

Command Code subscriptions have 5-hour and weekly windows and per-model plan gates. Rather than running one account dry while others sit idle, these packages drain the **current** account until it fails, then rotate to the next healthy account with the same provider, model, endpoint, headers and body — only the credential changes.

| Package | Harness | Runtime | Status |
|---|---|---|---|
| [`commandcode-fleet-opencode`](./packages/opencode) | OpenCode 2.x (incl. T3 Code's OpenCode driver) | ESM JS (no runtime deps) | Tested on OpenCode **2.5.1** |
| [`commandcode-fleet-dsh`](./packages/dsh) | DeepSeek Harness `>=0.2.0-rc.2 <0.4.0` | TypeScript → Node | Validated on DSH **0.2.1-rc.2** (0.3 shims included) |
| [`commandcode-fleet-proxy`](./packages/proxy) | Any Anthropic/OpenAI/Gemini/Ollama-compatible client (Claude Code, Codex, Cursor, Antigravity, Gemini CLI/SDK, Ollama, Pi, …) or Command Code CLI via native passthrough | Rust binary (`commandcode-fleet`) | Live-tested on Command Code Provider API; unit + mock integration tests |
| [`commandcode-fleet-cli`](./packages/cli) | `npx commandcode-fleet-cli` launcher | Node wrapper downloading release binary | Release asset launcher |

---

## Quick start

| You use… | Do this |
|---|---|
| **OpenCode** | Add two `commandcode` credentials, install the plugin (symlink `packages/opencode/index.js` or `opencode plugin add commandcode-fleet-opencode`), reload. |
| **DeepSeek Harness** | `dsh plugin --profile web add file:.../packages/dsh`, put `accounts` in your profile patch, add keys to `~/.dsh/.credentials.yaml`. |
| **Claude Code / Codex / Cursor / Gemini / Ollama / other** | `cd packages/proxy && cargo build --release`, configure `proxy.json`, run the proxy, point the client at `http://127.0.0.1:8787` (Anthropic/OpenAI/Gemini/Ollama endpoints). |
| **Command Code CLI itself** | Run the proxy with the `native` feature and set `COMMANDCODE_SANDBOX=true COMMANDCODE_API_URL=http://127.0.0.1:8788` — the CLI talks to `api.commandcode.ai` while the proxy swaps accounts, fails over and records usage. |

---

## Table of contents

- [Architecture](#architecture)
- [Why](#why)
- [How failover works](#how-failover-works)
- [Failure handling](#failure-handling)
- [State files](#state-files)
- [OpenCode plugin](#opencode-plugin)
- [DeepSeek Harness (DSH) plugin](#deepseek-harness-dsh-plugin)
- [Rust proxy (any harness)](#rust-proxy-any-harness)
- [Configuration reference](#configuration-reference)
- [Security model](#security-model)
- [Development](#development)
- [Tooling, tests & workflows](#tooling-tests--workflows)
- [Compatibility & validation](#compatibility--validation)
- [Troubleshooting](#troubleshooting)
- [Credits](#credits)
- [License](#license)

---

## Architecture

```mermaid
flowchart LR
  subgraph H1[OpenCode 2.x]
    OC[TUI / CLI / T3 Code]
  end
  subgraph H2[DeepSeek Harness]
    DSH[web / headless / acp]
  end
  subgraph H3[Other harnesses]
    CC[Claude Code]
    CX[Codex / Cursor / Antigravity / Pi]
  end

  OC -->|session.http hooks| OP[packages/opencode<br/>sticky failover plugin]
  DSH -->|LlmAdapter + Cordis plugin| DP[packages/dsh<br/>Command Code Go provider]
  CC -->|/v1/messages| PX[packages/proxy<br/>Rust axum proxy]
  CX -->|/v1/chat/completions /v1/responses| PX

  OP --> A1[(Command Code account A)]
  OP -. failover .-> A2[(Command Code account B)]
  DP --> A1
  DP -. failover .-> A2
  PX --> A1
  PX -. failover .-> A2
```

- **Adapters stay thin** and keep the same failover semantics. OpenCode and DSH must remain JS/TS because each harness loads plugins into its own JS runtime; the standalone proxy and its failover engine are Rust for zero-runtime distribution and streaming performance.
- **Model catalogs, protocol translation, tools, reasoning effort and images** stay where they belong: `opencode-cmd-provider` in OpenCode, the DSH adapter in `packages/dsh`, and Command Code's Provider API pass-through in the proxy.
- **The Rust proxy has two front doors.** The protocol port (`:8787`) is a provider: Anthropic, OpenAI, Gemini and Ollama shaped endpoints translated onto Command Code. The native port (`:8788`) is a transparent proxy: any Command Code wire request is relayed verbatim with credential swapping and route-aware policy. Both share accounts, sticky failover, state and the usage ledger; each feature can be disabled individually via config, environment or CLI.

## Why

- **Command Code quota is account-wide.** One account hits its 5-hour or weekly window; another may still be full. These packages keep using the healthy account and wrap back when it finally fails too.
- **Plan gates are common.** A `403 MODEL_NOT_IN_PLAN` blocks that model on that account (other models keep using it); auth failures disable the account. Either way the request retries on the next healthy account (if no output has streamed yet).
- **Zero per-request overhead.** Credential lists/keys are cached and invalidated on credential events, so a request is an in-memory lookup + one header swap.
- **No secrets in state.** State files contain only credential IDs/labels, quota windows, cooldowns and disabled flags (`0600`, atomic writes).

## How failover works

```text
request ──► sticky account A ──► 200 OK, stream output       (stay on A)
                    │
                    ├─► 429 quota window / 403 permission / 429 rate limit / 5xx
                    │        │
                    │        ├─ classify + persist account state (blocked / disabled / cooldown)
                    │        └─ retry the same request on account B (only before any output)
                    │
                    └─► A's window resets while B is serving ──► stay on B until B fails ──► wrap to A
```

Rules shared by all three packages:

- **Sticky drain, not round-robin.** The active account is preferred while healthy; a wrap happens only when the active account fails.
- **Same settings.** Only the account credential changes. Provider, model, base URL, headers, body, reasoning effort, tools and images pass through unchanged.
- **No replay after output.** Failover happens only before the first streamed chunk reaches the consumer. A partially streamed turn is surfaced as-is.
- **Account-wide quota blocks.** A quota window blocks that account until the reset time (default 5 hours when upstream gives no reset). Matches "use up one account, then switch".
- **Manual reset for disabled accounts.** Permission/auth failures disable the account until you reset it (OpenCode tool; state file in DSH/proxy).

## Failure handling

| Failure | Detection | Action | Blocked for |
|---|---|---|---|
| Quota window (`fiveHour`, `weekly`, `daily`, `monthly`, billing) | `rateLimit.window` + `rateLimit.reset` in the error body, or `usage limit for your plan` / `5-hour` / `weekly` / `PREMIUM_CREDITS_EXHAUSTED` / `USAGE_EXCEEDED`; OpenCode `provider.quota` / `402`; DSH `QUOTA` / `ACCOUNT_QUOTA` | Block the account, retry on the next one | Until `reset` (or default 5h / 7d / 24h / 30d) |
| Permission / auth | `401` / `403`, OpenCode `provider.auth`, DSH `PERMISSION` / `AUTH` / `INVALID_CREDENTIAL` | Disable account, retry on the next one | Until manual reset |
| Model plan gate (`MODEL_NOT_IN_PLAN`) | `403 MODEL_NOT_IN_PLAN` / model-not-in-plan | Block that model on the account (account stays healthy for other models), retry on the next one | Until reset |
| Rate limit (burst) | `429` without a quota window | Cooldown | 60s or `retry-after` |
| Server error | `5xx` / DSH `SERVER` | Cooldown | 60s |
| Missing credential | DSH `MISSING_CREDENTIAL` | Cooldown, try the next account | 60s |
| Invalid request / context window / abort / image offload | `400`, `ABORTED`, `TIMEOUT`, `CONTEXT_WINDOW_EXCEEDED`, `IMAGE_OFFLOAD_REQUIRED` | No failover — surfaced unchanged | — |
| Proxy: Go-plan `403 upgrade_required` | Upstream Provider API gate | Surfaced unchanged, **not** disabled (use OpenCode/DSH plugins for `/alpha/generate`) | — |

> A `403 MODEL_NOT_IN_PLAN` blocks only that model on the account; the account remains usable for other models. Clear the block with the OpenCode tool reset action, `commandcode-fleet reset [id]`, or by removing its entry in the DSH/proxy state file.

## State files

Both harnesses and the proxy keep durable state under one cache root with **separate files per harness** (account identifiers differ: OpenCode `cred_…` credential IDs vs DSH account keys vs proxy account IDs):

| Target | Default path |
|---|---|
| OpenCode | `~/.cache/commandcode-fleet/opencode/state.json` |
| DSH | `~/.cache/commandcode-fleet/dsh/state.json` |
| Rust proxy | `~/.cache/commandcode-fleet/proxy/state.json` |

Override the cache root with `XDG_CACHE_HOME`, or the full state directory with `COMMANDCODE_FLEET_STATE_DIR`.

State contains only credential IDs/labels, quota windows, cooldowns and disabled flags — **never API keys**. Writes are atomic (`tmp` + rename, mode `0600`) and skipped when nothing changed. OpenCode also reloads the file when another OpenCode process changes it; the legacy `~/.cache/opencode/commandcode-failover-state.json` path is read as a fallback on first load.

---

## OpenCode plugin

`packages/opencode` → npm `commandcode-fleet-opencode`.

### Install

**Requirements**

- OpenCode **2.x** (v2 plugin API; tested on 2.5.1)
- [`opencode-cmd-provider`](https://github.com/rashidrazak/opencode-cmd-provider) — provides the `commandcode` provider and catalog
- At least two `commandcode` API-key credentials saved in OpenCode

Once published to npm:

```sh
opencode plugin add commandcode-fleet-opencode
```

From a local checkout (OpenCode 2.5.x local plugin discovery):

```sh
git clone https://github.com/hongkongkiwi-ai-lab/commandcode-fleet.git
ln -sf "$PWD/commandcode-fleet/packages/opencode/index.js" \
  ~/.config/opencode/plugins/commandcode-fleet.js
```

Reload OpenCode:

```sh
opencode service restart    # or: opencode reload
```

### Add accounts

Use `/connect` in the TUI or the CLI once per account:

```sh
opencode auth login commandcode
```

OpenCode stores multiple credentials for the same integration. Verify with:

```sh
opencode auth export     # includes secrets — redact before sharing
opencode models | grep '^commandcode/'
```

The plugin starts from OpenCode's native active credential and keeps the native active credential in sync after a switch, so usage panels and `cmd_plan_summary` report the account actually serving traffic.

### Use

Pick any `commandcode` model via `/models` and chat. `[CMD] ` is stripped from model display names (`Claude Fable 5`, `Muse Ember 1.1`, …).

Manage accounts with the `commandcode_failover` tool:

| Action | Arguments | Effect |
|---|---|---|
| `status` | — | Account health, current account, cooldowns/quota windows |
| `use` | `credentialID` or `label` | Make an account current (sticky) |
| `enable` | `credentialID` or `label` | Re-enable a disabled account and clear its block |
| `disable` | `credentialID` or `label` | Remove an account from rotation |
| `reset` | optional `credentialID` / `label` | Clear disabled/cooldown/quota state for one or all accounts |
| any action | optional `providerID` | Target a configured provider (default `commandcode`) |

### Multiple providers

The same sticky failover works for any OpenCode provider whose integration stores API-key credentials and uses Bearer auth. Default providers: `commandcode,deepseek`.

```jsonc
// ~/.config/opencode/opencode.json
{
  "plugins": [
    {
      "package": "commandcode-fleet-opencode",
      "options": { "providers": ["commandcode", "deepseek", "zai-coding-plan"] }
    }
  ]
}
```

```sh
# local file plugin (no options object): use the environment
COMMANDCODE_FLEET_PROVIDERS="commandcode,deepseek" opencode
```

### OpenCode configuration

Optional upstream provider settings in `~/.config/opencode/opencode.json`:

```jsonc
{
  "providers": {
    "commandcode": {
      "settings": {
        // Rotate faster on burst 429s. opencode-cmd-provider otherwise retries the
        // same key twice before surfacing the error to the failover hook.
        "maxRetries": 0
      }
    }
  }
}
```

| Setting | Default | Description |
|---|---|---|
| `options.providers` / `COMMANDCODE_FLEET_PROVIDERS` | `commandcode,deepseek` | Provider IDs to manage. Credentials must exist for each provider; auth must be Bearer. |
| `options.proxyUrl` / `COMMANDCODE_FLEET_PROXY_URL` | unset | Optional proxy mode: rewrite Command Code requests to the native listener, skip local rotation, and delegate accounts/usage to the proxy. |
| `options.proxyToken` / `COMMANDCODE_FLEET_CLIENT_TOKEN` | unset | Client token used with proxy mode when the proxy has client auth enabled. |
| `options.protocolUrl` / `COMMANDCODE_FLEET_PROTOCOL_URL` | derived from `proxyUrl` (8788→8787) | Protocol URL for fleet `usage` / `health` / `dashboard` tool actions. |
| `COMMANDCODE_FLEET_STATE_DIR` | `~/.cache/commandcode-fleet/opencode` | Override state directory. |

`[CMD] ` name stripping applies to `commandcode` only.

---

## DeepSeek Harness (DSH) plugin

`packages/dsh` → npm `commandcode-fleet-dsh`. Bidirectional fork of [`jiesou/dsh-commandcode-go-provider`](https://github.com/jiesou/dsh-commandcode-go-provider) **0.1.16** (MIT), targeting DSH `>=0.2.0-rc.2 <0.4.0`, extended with pooled multi-account failover. Runtime shims cover DSH 0.3 differences (`LlmError.fromFailure`, image target field spellings, credential validation); 0.3 is not live-tested yet.

Kept from upstream:

- Live Go catalog scan from `https://api.commandcode.ai/provider/v1/models?view=client` (plan membership, input modalities, reasoning efforts).
- `/alpha/generate` streaming with full message/tool/image/reasoning translation, retry ladder and idle watchdog.
- DSH credential seam, configurable provider entries, and settings form.

Added:

- **Sticky failover pool** across accounts with the same error classification and persisted state.
- Configurable pooled route (`provider`, default `commandcode`) and `displayName`, plus `failover: false` for upstream per-account routes.
- Optional `proxyUrl` mode delegating `/alpha/generate` and catalog scans to the Rust native listener with local failover disabled.

### Install

**Requirements:** DSH `>=0.2.0-rc.2 <0.4.0` (validated on **0.2.1-rc.2**), Node `^22.19.0 || >=24.0.0`.

```sh
dsh plugin --profile web add file:./commandcode-fleet/packages/dsh
# or once published: dsh plugin --profile web add commandcode-fleet-dsh
```

The package ships its `cordis.patch.yml` and inserts itself into the profile layer stack as `commandcode-go-provider`.

### Configuration

**1. Credentials** in `~/.dsh/.credentials.yaml` (or the profile credential service):

```yaml
COMMANDCODE_API_KEY: "user_account_1_key"
COMMANDCODE_API_KEY_2: "user_account_2_key"
```

**2. Profile patch** (e.g. `~/.dsh/profiles/web/cordis.patch.yml`):

```yaml
- id: commandcode-go-provider
  name: commandcode-fleet-dsh
  config:
    accounts:
      main:
        displayName: Command Code 1
        apiKeyEnv: COMMANDCODE_API_KEY
      backup:
        displayName: Command Code 2
        apiKeyEnv: COMMANDCODE_API_KEY_2
    failover: true              # default: one pooled route with sticky failover
    # provider: commandcode     # pooled provider route id (default `commandcode`)
    # displayName: Command Code # picker label for the pooled route
    # proxyUrl: http://127.0.0.1:8788 # delegate accounts/failover/usage to the proxy
    baseURL: https://api.commandcode.ai
    maxTokens: 64000
    defaultContextWindow: 1000000
    maxRequestImageBytes: 2097152
    http1: false
    # retryPolicy: { ... }      # DSH RetryPolicyConfig (per-account override allowed)
```

`failover: true` pools every account behind one provider route (`provider`, default `commandcode`); the picker shows it once and requests drain accounts stickily. Top-level fields are shared defaults; each account may override `displayName`, `apiKeyEnv`, `baseURL`, `maxTokens`, `defaultContextWindow`, `maxRequestImageBytes`, `retryPolicy`.

### Legacy per-account routes

Set `failover: false` to restore upstream behaviour: each `accounts` key becomes its own provider route (`main`, `backup`, …) with its own picker entry, sharing the scanned catalog.

### Reset a disabled account

```sh
rm ~/.cache/commandcode-fleet/dsh/state.json
```

Then reload the profile.

---

## Rust proxy (provider + transparent proxy)

`packages/proxy` → `commandcode-fleet-proxy` (CLI binary `commandcode-fleet`). A standalone Rust binary (axum + tokio + reqwest, no Node runtime) with two front doors over the same account pool, sticky failover, state and usage ledger:

- **Provider port (`:8787`)**: Anthropic, OpenAI, Gemini and Ollama compatible endpoints for Claude Code, Codex CLI, Cursor, Antigravity, Gemini CLI/SDK, Ollama clients, Pi, Continue, Aider and third-party apps.
- **Native passthrough port (`:8788`)**: transparent Command Code reverse proxy. Point the Command Code CLI at it and it believes it is talking to `api.commandcode.ai`; the proxy relays requests, swaps credentials by route policy, fails over pooled generation calls and records usage.

Each feature group can be enabled or disabled in config, environment or CLI. See [`packages/proxy/README.md`](./packages/proxy/README.md) for the full reference.

### Build & run

```sh
cd packages/proxy
cargo build --release
./target/release/commandcode-fleet --config ~/.config/commandcode-fleet/proxy.json
```

Config (`~/.config/commandcode-fleet/proxy.json`):

```json
{
  "base_url": "https://api.commandcode.ai",
  "host": "127.0.0.1",
  "port": 8787,
  "native_host": "127.0.0.1",
  "native_port": 8788,
  "mitm_host": "127.0.0.1",
  "mitm_port": 0,
  "http1": false,
  "features": {
    "anthropic": true,
    "openai": true,
    "gemini": true,
    "ollama": true,
    "native": true,
    "usage": true,
    "usage_poll": false,
    "mitm": false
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

- `accounts[].apiKeyEnv` names an environment variable (recommended). `apiKey` is accepted but not recommended.
- Optional `client_token_env` / `client_token` / `COMMANDCODE_FLEET_CLIENT_TOKEN` requires a token on proxy endpoints (health and dashboard stay public); see [`packages/proxy/README.md`](./packages/proxy/README.md).
- `model_map` maps client model IDs to upstream Command Code model IDs on protocol endpoints (not native passthrough).
- `native_audit: true` / `COMMANDCODE_FLEET_NATIVE_AUDIT=1` logs every native request route policy.
- Without a config file: `COMMANDCODE_API_KEYS="key1,key2"`, `COMMANDCODE_API_KEY`, or the Command Code CLI variable `COMMAND_CODE_API_KEY`.
- CLI flags: `--config <path>`, `--state <path>`, `--host`, `--port`, `--native-host`, `--native-port` (`0` disables), `--mitm-host`, `--mitm-port` (`0` disables; use `443` or `8443` with `--enable mitm`), `--enable <list>`, `--disable <list>`, `--help`, `--version`; plus `warp [options] -- <command>` to launch a client with proxy env vars preconfigured.
- Env: `COMMANDCODE_FLEET_PROXY_HOST`, `COMMANDCODE_FLEET_PROXY_PORT`, `COMMANDCODE_FLEET_NATIVE_HOST`, `COMMANDCODE_FLEET_NATIVE_PORT`, `COMMANDCODE_FLEET_MITM_HOST`, `COMMANDCODE_FLEET_MITM_PORT`, `COMMANDCODE_FLEET_FEATURES`, `COMMANDCODE_FLEET_CLIENT_TOKEN`, `COMMANDCODE_FLEET_NATIVE_AUDIT`, `COMMANDCODE_FLEET_EVENTS_LOG`, `COMMANDCODE_FLEET_EVENTS_MAX_BYTES`, `COMMANDCODE_FLEET_STREAM_IDLE_TIMEOUT_SECS`, `COMMANDCODE_FLEET_CLI_VERSION`, `COMMANDCODE_FLEET_USAGE_POLL_INTERVAL_SECS`, `COMMANDCODE_FLEET_STATE_DIR`, `XDG_CACHE_HOME`, `XDG_CONFIG_HOME`.
- State: `~/.cache/commandcode-fleet/proxy/state.json`; local MITM CA: `~/.cache/commandcode-fleet/proxy/ca/ca.pem`.
- `commandcode-fleet ca` creates/prints the local CA and platform trust commands; `setup command-code-desktop` prints the `/etc/hosts`, trust, and `--enable mitm --mitm-port 443` launch commands. `setup opencode --write` and `setup command-code-byok --write` register native providers automatically (first-party OpenCode `provider` config / Command Code `~/.commandcode/providers.json`).

### Feature switches

| Feature | Default | Endpoints / behavior |
|---|---|---|
| `anthropic` | `true` | `POST /v1/messages`, `POST /v1/messages/count_tokens` |
| `openai` | `true` | `POST /v1/chat/completions`, `POST /v1/responses`, `POST /v1/embeddings`, `GET /v1/models`, `GET /v1/models/{model}` |
| `gemini` | `true` | `POST /v1beta/models/{model}:generateContent`, `:streamGenerateContent` (`?alt=sse`), `:countTokens`, `GET /v1beta/models` |
| `ollama` | `true` | `POST /api/chat`, `POST /api/generate`, `/api/embed`, `/api/embeddings`, `/api/show`, `GET /api/tags`, `GET /api/version` |
| `native` | `true` | Native catch-all passthrough listener on `native_port` (default `8788`; `0` disables) |
| `usage` | `true` | Per-account usage ledger (recorded from responses) + `GET /usage` |
| `usage_poll` | `false` | Background polling of `/v1/usage/summary` per account into `GET /usage` |
| `mitm` | `false` | Local CA + HTTPS interception listener on `mitm_port` (default `0`; disabled) for hardcoded desktop clients |
| `all` | — | Convenience alias in `--enable` / `--disable` / env feature lists |

Config uses `features.<name>`; `COMMANDCODE_FLEET_FEATURES=openai,gemini,usage` sets the exact enabled set; `--enable` / `--disable` apply after config and env. Disabled protocol groups return 404; disabled `usage` removes `GET /usage`; disabled `native` does not start the second listener. `GET /healthz` remains available on the protocol port.

### Protocol endpoints

| Endpoint | Feature | Upstream | Notes |
|---|---|---|---|
| `GET /` | always | — | Live HTML dashboard (features, account health, usage) |
| `POST /v1/chat/completions` | `openai` | `/provider/v1/chat/completions` | OpenAI Chat Completions (streaming + non-streaming) |
| `POST /v1/responses` | `openai` | `/provider/v1/responses` | OpenAI Responses (pass-through) |
| `POST /v1/embeddings` | `openai` | `/provider/v1/embeddings` | OpenAI embeddings pass-through (requires upstream support) |
| `GET /v1/models` | `openai` | `/provider/v1/models` | Model catalog; query string forwarded |
| `GET /v1/models/{model}` | `openai` | `/provider/v1/models/{model}` | Single model lookup |
| `POST /v1/messages` | `anthropic` | `/provider/v1/messages` | Anthropic Messages (streaming + non-streaming) |
| `POST /v1/messages/count_tokens` | `anthropic` | `/provider/v1/messages/count_tokens` | Claude Code token counting |
| `POST /v1beta/models/{model}:generateContent` | `gemini` | `/provider/v1/chat/completions` | Gemini request/response translation |
| `POST /v1beta/models/{model}:streamGenerateContent?alt=sse` | `gemini` | `/provider/v1/chat/completions` | Gemini SSE stream; without `alt=sse` collects chunks into a JSON array after completion |
| `POST /v1beta/models/{model}:countTokens` | `gemini` | — | Local approximate token estimate |
| `GET /v1beta/models` | `gemini` | `/provider/v1/models?view=client` | Gemini `models/{id}` list |
| `POST /api/chat` | `ollama` | `/provider/v1/chat/completions` | Ollama chat (streaming NDJSON or JSON) |
| `POST /api/generate` | `ollama` | `/provider/v1/chat/completions` | Ollama completion |
| `POST /api/embed`, `/api/embeddings` | `ollama` | `/provider/v1/embeddings` | Ollama embed APIs (new + legacy shapes) |
| `POST /api/show` | `ollama` | `/provider/v1/models?view=client` | Ollama model details/capabilities |
| `GET /api/tags` | `ollama` | `/provider/v1/models?view=client` | Ollama model list with details |
| `GET /api/version` | `ollama` | — | Proxy version |
| `GET /healthz` | always | — | Account health/current account + enabled features |
| `GET /usage` | `usage` | — | Combined per-account usage report |

Client credentials are ignored; the proxy substitutes the selected account key as `Authorization: Bearer …` and forwards `content-type`, `anthropic-version`, `anthropic-beta`, `openai-beta`, `accept`; query strings are preserved. Failover happens before any response body is streamed. `model_map` can rewrite client model IDs to upstream Command Code model IDs on protocol endpoints.

Gemini support includes contents/system instructions, inline images, function tools/calls/responses, generation config (temperature, top_p, max_tokens, stop, thinking), streaming SSE with `usageMetadata`, and Gemini-shaped errors. Ollama support maps `/api/chat` and `/api/generate` messages/prompt/options/tools, sniffs image MIME from base64 prefixes, streams NDJSON chunks, reports `prompt_eval_count`/`eval_count`, and serves real `/api/show`, `/api/embed`, `/api/embeddings` shapes.

### Native Command Code passthrough

```sh
# or: commandcode-fleet warp -- command-code
COMMANDCODE_SANDBOX=true \
COMMANDCODE_API_URL=http://127.0.0.1:8788 \
COMMANDCODE_API_KEY=dummy \
command-code
```

The native listener forwards any method/path/query/header/body to `base_url + path_and_query`, strips hop-by-hop headers, replaces credential headers (including `Cookie`) with the selected account key, drops upstream `Set-Cookie` on non-auth routes, never forwards `x-proxy-token`, and applies route policy:

| Route class | Examples | Account policy | Failover |
|---|---|---|---|
| Generation | `/alpha/generate`, `/v1/generate`, `/v1/agent/generate`, `/v1/messages`, `/v1/openai`, `/provider/v1/{chat/completions,messages,responses,systemone}` | Sticky pooled | Yes, before streaming; usage recorded |
| Metadata | `/v1/usage/*`, `/v1/whoami`, `/v1/billing/*`, `/v1/ads`, `/v1/wrapped`, `/v1/namespaces`, `/v1/notices`, `/provider/v1/models`, `/provider/v1/notices` | Current account pinned | No rotation |
| Auth | `/auth/*`, `/v1/auth`, `/login*`, `/logout*`, `/callback*`, `/oauth*` | Client credentials, cookies and `Set-Cookie` untouched | No |
| Side-effect / telemetry | `/v1/share/*`, `/v1/fingerprint/*`, `/v1/lifecycle-events`, `/v1/telemetry/*`, `/v1/taste/*`, `/v1/artifacts`, `/v1/sandbox/*`, `/v1/web-search`, `/v1/web-fetch` | Current account | No retry/replay |
| Other | any other path | Current account | No retry/replay |

Native health: `GET /__proxy/healthz`. `native_audit: true` logs every native request method/path → policy. Desktop/hardcoded Command Code builds can use the built-in HTTPS interception listener: run `commandcode-fleet ca`, add `127.0.0.1 api.commandcode.ai` to `/etc/hosts`, trust the local CA, then start with `--enable mitm --mitm-port 443` (or `8443` + a port redirect). `setup command-code-desktop` prints the full sequence. The listener terminates TLS (HTTP/1.1 + HTTP/2) with a leaf cert for `api.commandcode.ai` / `*.commandcode.ai` and feeds decrypted requests through the same native passthrough route policy and credential swap. Without TLS interception, use the native BYOK provider route (`setup command-code-byok --write`).

`warp` sets the proxy environment variables for a child client (`ANTHROPIC_BASE_URL`, `OPENAI_BASE_URL`, `OLLAMA_HOST`, Gemini base URL vars, `COMMANDCODE_SANDBOX`/`COMMANDCODE_API_URL`, placeholder credentials or client token) so `commandcode-fleet warp -- claude|codex|gemini|ollama|command-code` works without manual env setup.

### Usage aggregation

When `usage` is enabled, successful generation responses are parsed from OpenAI, Anthropic, native `/alpha/generate`, Gemini and Ollama paths. `GET /usage` returns per-account `requests`, `input_tokens`, `output_tokens`, `cache_read_tokens`, `reasoning_tokens`, `updated_at_ms`, plus summed `totals`. Because Command Code's `/v1/usage/summary` is per-credential, the proxy exposes its own combined ledger instead of stitching upstream summaries; enable `usage_poll` to fetch and expose each account's raw upstream summary as `upstream_summary`. Usage state is written in batches (25 requests or 5 seconds) and flushed on drop.

### Point a client at it

```sh
# Claude Code (posts /v1/messages)
ANTHROPIC_BASE_URL=http://127.0.0.1:8787 ANTHROPIC_API_KEY=dummy claude

# Codex / OpenAI-compatible clients
OPENAI_BASE_URL=http://127.0.0.1:8787/v1 OPENAI_API_KEY=dummy codex

# Gemini-compatible clients: base URL http://127.0.0.1:8787
# Ollama clients: OLLAMA_HOST=http://127.0.0.1:8787

# Command Code CLI (native passthrough)
COMMANDCODE_SANDBOX=true COMMANDCODE_API_URL=http://127.0.0.1:8788 COMMANDCODE_API_KEY=dummy command-code

# Native provider registration without URL rewriting:
commandcode-fleet setup opencode --write          # OpenCode provider config (~/.config/opencode/opencode.json)
commandcode-fleet setup command-code-byok --write # Command Code BYOK (~/.commandcode/providers.json)

# Warp launcher sets all client env vars automatically:
commandcode-fleet warp -- claude
commandcode-fleet warp -- codex
commandcode-fleet warp -- gemini
commandcode-fleet warp -- command-code
```

Dashboard: open `http://127.0.0.1:8787/` (use `/?token=<client-token>` when client auth is enabled). Account rows support `use`, `enable`, `disable`, and `reset` actions.

Cursor / custom OpenAI providers: base URL `http://127.0.0.1:8787/v1`, any non-empty API key.

### Management API, CLI, observability & packaging

- **Admin API** (protected by `client_token` when configured): `GET /api/status`, `GET /api/accounts`, `GET /api/usage`, `POST /api/accounts/{id}/use|enable|disable|reset`, `POST /api/accounts/reset`, `POST /api/reload`, `GET /metrics` (Prometheus text exposition). `SIGHUP` or `/api/reload` re-reads config/accounts/credentials/model map/pricing/client token; listen ports and feature switches require restart.
- **CLI**: `commandcode-fleet status|accounts|usage|metrics|doctor|stats|init|ca`, `use|enable|disable|reset <account-id>`, `setup <opencode|dsh|command-code|command-code-byok|command-code-desktop|claude|codex|gemini|ollama>` (`--write` merges generated OpenCode/BYOK config; `--file` overrides the destination), `doctor --live` (upstream auth + models catalog + usage summary), `warp --auto-start -- <client>` (starts the daemon if unreachable), `--url` / `--token` overrides.
- **Native provider registration**: described Command Code auth stores an API key only (confirmed in the CLI bundle: no refresh token or OAuth refresh endpoint), so key refresh is per-request re-resolution of env/file/CLI-auth sources (`~/.commandcode/auth.json` `apiKey` included). OpenCode 2.5.1 native custom providers are supported via `setup opencode --write` (verified with `opencode --standalone models`); Command Code BYOK via `setup command-code-byok --write`; desktop hardcoded TLS traffic via `features.mitm` + `commandcode-fleet ca`.
- **Credential refresh & usage details**: env/file/CLI-auth account keys are re-resolved per request (`COMMAND_CODE_API_KEY` also accepted when no config file is used); `GET /usage` includes per-model totals; streaming responses peek the first event so pre-output errors fail over to another account with buffered bytes replayed.
- **Offline stats**: usage events append to `~/.cache/commandcode-fleet/proxy/events.jsonl` (toggle `events_log` / `COMMANDCODE_FLEET_EVENTS_LOG`); `commandcode-fleet stats [--file …] [--json]` aggregates by account/model/mode and computes optional costs from config `pricing`.
- **Routing upgrades**: session affinity (`x-session-id` / `x-conversation-id` / `x-fleet-session` headers or JSON `session_id`/`sessionId`/`conversation_id`, 24h TTL), per-account `models` allowlists, and model-scoped `MODEL_NOT_IN_PLAN` blocks. Inbound `gzip`/`deflate`/`zstd` request bodies are decoded; WebSocket upgrade attempts return HTTP 426; `stream_idle_timeout_secs` bounds idle upstream reads.
- **Packaging**: root `Dockerfile` + `docker-compose.yml` (Docker build in CI); service templates in `packaging/systemd/commandcode-fleet.service` and `packaging/launchd/com.hongkongkiwi.commandcode-fleet.plist`; Homebrew formula template at `packaging/homebrew/commandcode-fleet.rb`; `npx commandcode-fleet-cli` launcher package; release workflow publishes native binaries with SHA-256 checksums for Linux, macOS (x86_64/arm64) and Windows alongside npm/crate releases.

### Scope & limitations

- **Provider API accounts only for protocol endpoints.** The provider port forwards to `/provider/v1/...`. A Go-only plan returns `403 upgrade_required`, surfaced unchanged and not treated as a failure (use the OpenCode/DSH plugins or route Command Code CLI through the native listener for `/alpha/generate`).
- Live verification with a real Command Code account confirmed: `GET /provider/v1/models`, `GET /v1/usage/summary`, OpenAI-compatible `POST /provider/v1/chat/completions` (tools + non-stream + up-to-date streaming), and the `/provider/v1/messages` route. Plan availability varies per model/account; this account's Anthropic-only models returned permission 403 with no charge. Upstream currently returns **404** for `/provider/v1/embeddings` and `/provider/v1/messages/count_tokens`, so protocol endpoints forward that 404; Gemini `countTokens` is a local approximate estimate. `streamGenerateContent` without `alt=sse` returns a complete JSON array after completion, while `alt=sse` streams incrementally.
- Binds `127.0.0.1:8787` and `127.0.0.1:8788` with **no client auth** by default (`client_token_env` / `COMMANDCODE_FLEET_CLIENT_TOKEN` enables token auth); don't expose them publicly. `features.mitm` is off and `mitm_port` is `0` by default; when enabled, the listener uses the local CA generated under the state cache and still requires the client host mapping + CA trust (and root/port redirect for port 443).
- Streaming is forwarded chunk-by-chunk; mid-stream upstream errors end the client stream (no replay after output).

---

## Configuration reference

### DSH `config` fields

| Field | Type | Default | Description |
|---|---|---|---|
| `accounts` | object | `{}` | Named accounts. Pool members when `failover: true`; provider routes when `false`. Empty = synthetic single account from top-level fields. |
| `failover` | boolean | `true` | Pool accounts behind one route with sticky failover. `false` = upstream per-account routes. |
| `provider` | string | `commandcode` | Provider route id for the pooled failover provider. |
| `displayName` | string | `Command Code` / `Command Code Go` | Picker label (`Command Code` when pooling multiple accounts, `Command Code Go` otherwise). |
| `proxyUrl` | URL | unset | Optional proxy URL (`http://127.0.0.1:8788`): send `/alpha/generate` and catalog scans to the proxy with a placeholder key and disable local failover. |
| `apiKeyEnv` | credential ref | `COMMANDCODE_API_KEY` | Default credential reference for accounts. |
| `baseURL` | URL | `https://api.commandcode.ai` | Gateway base URL (`/alpha/generate` appended). |
| `maxTokens` | number | `64000` | Default per-request output cap. |
| `defaultContextWindow` | number | `1000000` | Fallback context capacity when a model has no catalog value. |
| `maxRequestImageBytes` | number | `2097152` (2 MiB) | Inline base64 image budget per request before the harness offloads oldest images. |
| `retryPolicy` | object | DSH default | Provider-owned retry policy. |
| `http1` | boolean | `false` | Force HTTP/1.1 (avoids Cloudflare HTTP/2 `ENHANCE_YOUR_CALM` bursts). |

Per-account overrides: `displayName`, `apiKeyEnv`, `baseURL`, `maxTokens`, `defaultContextWindow`, `maxRequestImageBytes`, `retryPolicy`.

### Rust proxy config fields

| Field | Type | Default | Description |
|---|---|---|---|
| `base_url` | URL | `https://api.commandcode.ai` | Command Code root (`/provider/v1/...` for protocol endpoints, verbatim paths for native mode). |
| `host` | string | `127.0.0.1` | Protocol port bind host. |
| `port` | number | `8787` | Protocol port bind port. |
| `native_host` | string | protocol host | Native passthrough listener bind host. |
| `native_port` | number | `8788` | Native listener port; `0` or `features.native: false` disables it. |
| `http1` | boolean | `false` | Use HTTP/1.1 for upstream connections. |
| `accounts` | array | required (or env keys) | `{ id, label?, apiKeyEnv? , apiKey? }` entries. |
| `features` | object | all true except `usage_poll` | Switches for `anthropic`, `openai`, `gemini`, `ollama`, `native`, `usage`, `usage_poll`. |
| `usage_poll_interval_secs` | number | `300` | Interval for optional `/v1/usage/summary` polling. |
| `model_map` | object | `{}` | Client model id → upstream Command Code model id for protocol endpoints. |
| `native_audit` | boolean | `false` | Log native request method/path → route policy. |
| `client_token` / `client_token_env` | string | unset | Optional token required on proxy endpoints except health/dashboard; prefer env. |
| `events_log` | boolean | `true` | Append per-request usage events to `events.jsonl` for offline `stats`. |
| `events_max_bytes` | number | `10485760` | Rotate `events.jsonl` to `.1` once it exceeds this size (`0` disables). |
| `stream_idle_timeout_secs` | number | `300` | Upstream read/stream idle timeout (`0` disables). |
| `pricing` | object | `{}` | Optional per-model USD per-million pricing (`input_per_million`, `output_per_million`, optional `cache_read_per_million`, `reasoning_per_million`) used by `stats` cost estimates. |
| `accounts[].models` | array | `[]` (all) | Optional per-account model allowlist for plan/model-aware routing. |
| `accounts[].apiKeyFile` | path | unset | Read an account key from a file (supports `~/`), alternative to `apiKeyEnv`. |

---

## Security model

- **No keys in state files.** State stores only account IDs/labels, quota windows, cooldowns, disabled flags and usage totals; files are atomic and mode `0600`.
- **No keys in logs or tool output.** Error messages redact `user_***` and `Bearer ***`; the OpenCode tool and proxy `/healthz`/`/usage` never expose credentials.
- **Credential sources.**
  - OpenCode: credentials stay in OpenCode's credential store, resolved via host APIs.
  - DSH: credentials stay in `~/.dsh/.credentials.yaml` / the DSH credential service.
  - Rust proxy: accounts reference environment variables (`apiKeyEnv`); client-supplied credentials are ignored and replaced with the selected account key on protocol and non-auth native routes (including `Cookie` stripping and upstream `Set-Cookie` filtering). Native auth routes (`/auth/*`, `/login*`, `/callback*`, etc.) forward the client credentials, cookies and `Set-Cookie` untouched. Optional `client_token` requires a token on proxy endpoints; `x-proxy-token` is consumed locally and never forwarded.
- **Proxy exposure.** Protocol port binds `127.0.0.1:8787` and native port `127.0.0.1:8788` by default with **no client authentication** unless `client_token` / `COMMANDCODE_FLEET_CLIENT_TOKEN` is configured. Put an authenticating proxy in front if you bind elsewhere.
- **Never commit API keys.** Use environment/credential references; see [`SECURITY.md`](./SECURITY.md).

---

## Development

pnpm workspace monorepo + one Rust crate:

```text
commandcode-fleet/
├── packages/
│   ├── opencode/              # OpenCode v2 plugin (plain ESM JS, zero deps)
│   │   ├── index.js
│   │   ├── test/plugin.test.mjs
│   │   └── package.json
│   ├── dsh/                   # DSH 0.2.x/0.3.x provider (TypeScript → lib/)
│   │   ├── src/               # adapter, failover pool, protocol, models, index
│   │   ├── lib/               # built output (committed for file/git installs)
│   │   ├── test/
│   │   ├── cordis.patch.yml
│   │   └── package.json
│   └── proxy/                 # Rust proxy binary + library
│       ├── Cargo.toml
│       ├── README.md          # full proxy modes/endpoint/feature reference
│       ├── src/               # config, classify, pool, usage, server, gemini, ollama, native, mitm, stream_guard, main
│       └── tests/             # proxy integration tests + env-gated live endpoint checks
├── .github/
│   ├── workflows/ci.yml       # Node 22/24 + Rust fmt/clippy/test
│   ├── workflows/release.yml  # tag-driven npm + cargo publish
│   └── dependabot.yml
├── Dockerfile / docker-compose.yml  # container packaging
├── packaging/                 # systemd + launchd service templates
├── biome.json                 # JS/TS lint + format
├── rustfmt.toml / rust-toolchain.toml
├── pnpm-workspace.yaml
└── package.json               # workspace scripts
```

```sh
pnpm install
pnpm check:all        # Biome + DSH build/tests + OpenCode tests + Rust fmt/clippy/tests
```

Individual commands:

```sh
pnpm lint             # biome check .
pnpm format           # biome format --write .
pnpm build            # compile packages/dsh/src → packages/dsh/lib
pnpm test             # DSH tests + OpenCode tests + syntax check
pnpm proxy:fmt:check
pnpm proxy:clippy
pnpm proxy:test
pnpm proxy:build      # cargo build --release
```

- `packages/dsh/lib` is committed so `dsh plugin add file:…` / git installs work without a build step; run `pnpm build` after editing `src/`. CI verifies the committed output matches.
- See [`CONTRIBUTING.md`](./CONTRIBUTING.md) for contribution flow and design guidelines.

## Tooling, tests & workflows

| Tool / workflow | Purpose |
|---|---|
| **Biome** (`biome.json`) | Formatting and linting for `packages/opencode`, `packages/dsh/src` + tests, and package JSON. `pnpm lint`, `pnpm format`. |
| **rustfmt + clippy** | Rust formatting (`rustfmt.toml`) and lints (`cargo clippy --all-targets -- -D warnings`). |
| **TypeScript** | DSH package builds with `tsc` (strict). |
| **Node test runner** | OpenCode + DSH unit tests (`node --test`). |
| **Cargo tests** | Rust classifier/pool/usage unit tests + mock-upstream integration tests for failover, usage, Gemini, Ollama, native passthrough and feature toggles. |
| **CI** (`.github/workflows/ci.yml`) | Node 22/24: `pnpm install --frozen-lockfile`, `pnpm check`, verify committed DSH `lib/`; Rust: fmt, clippy, `cargo test --locked`. |
| **Release** (`.github/workflows/release.yml`) | On a `v*` tag (or manual dispatch): publishes both npm packages and the Rust crate. Requires `NPM_TOKEN` and `CARGO_REGISTRY_TOKEN` secrets. |
| **Dependabot** | Weekly grouped npm, cargo, and GitHub Actions updates. |
| **Templates** | PR template, bug report and feature request issue forms. |

---

## Compatibility & validation

| Target | Version | Validation |
|---|---|---|
| OpenCode | 2.5.1 | Live plugin load + Command Code request; sticky quota rotation; 403 permission disable; `commandcode_failover` tool; clean model names in OpenCode and T3 Code; multi-provider hooks register cleanly. Native provider config writer verified via `opencode --standalone models` (102 `commandcode-fleet/*` models). |
| DSH | 0.2.1-rc.2 | Installs into an isolated profile, appears in `--dump-config` / `--dump-config-schema`, module imports cleanly, build + config/failover unit tests pass. DSH 0.3 has runtime shims and a widened peer range; not live-tested. |
| Rust proxy | Command Code Provider API | `cargo test` (classifier/pool/usage/route-policy/TLS listener + mock-upstream integration tests for failover, usage, Gemini, Ollama, native passthrough, feature toggles) plus env-gated live checks (`COMMANDCODE_FLEET_LIVE=1 cargo test --test live`) confirming models, usage summary, chat/tools, streaming, and live HTTPS-interception `/v1/whoami` credential swap over HTTP/2 and HTTP/1.1. |
| CI | Node 22 / 24, Rust stable | All checks in `.github/workflows/ci.yml`. |

---

## Troubleshooting

| Symptom | Fix |
|---|---|
| OpenCode: no failover | Confirm `opencode-cmd-provider` is installed and ≥2 `commandcode` credentials exist (`opencode auth export`). Run `commandcode_failover` with `{"action":"status"}`. |
| OpenCode: model blocked after a request | `MODEL_NOT_IN_PLAN` blocks that model on the account until reset. Run `commandcode_failover` with `{"action":"reset"}` (or `credentialID`). |
| OpenCode: state seems stale after manual edits | State reloads when mtime changes (checked every 2s); `status` forces a refresh, or restart the service. |
| OpenCode: `[CMD] ` still showing | Ensure only `commandcode-fleet` is active, remove old split local plugin files, reload (`opencode service restart`). |
| OpenCode: hooks not firing for a provider | Check its auth is Bearer; providers default to `commandcode,deepseek` — set `COMMANDCODE_FLEET_PROVIDERS` / `options.providers`. |
| DSH: no models / initial scan failed | Catalog endpoint (`https://api.commandcode.ai/provider/v1/models?view=client`) unreachable; the plugin keeps the previous catalog and logs a warning. |
| DSH: account stuck disabled | Remove its entry or file at `~/.cache/commandcode-fleet/dsh/state.json` and reload the profile. |
| DSH: plugin not picked up | Confirm DSH is in `>=0.2.0-rc.2 <0.4.0`, package installed in the profile, and `cordis.patch.yml` composed (`dsh --profile web --dump-config`). |
| Proxy: `403 upgrade_required` | Account is Go-only (no Provider API access). Use the OpenCode or DSH plugin for `/alpha/generate`, or add a Provider-API plan account. |
| Proxy: all accounts cooling down | Check `/healthz`; either wait for reset or delete the proxy state file to reset. |
| Proxy: endpoint returns 404 | Its feature group is disabled (`features.*`, `COMMANDCODE_FLEET_FEATURES`, `--disable`). Check `GET /healthz` `features`. |
| Proxy: native listener not running | `features.native` must be true and `native_port` non-zero (`--native-port 0` or `COMMANDCODE_FLEET_NATIVE_PORT=0` disables it). Check `/__proxy/healthz`. |
| Proxy: HTTPS interception disabled / TLS fails | Enable `mitm` and set a port (`--enable mitm --mitm-port 443`; `0` disables), map `api.commandcode.ai` to `127.0.0.1`, and trust `~/.cache/commandcode-fleet/proxy/ca/ca.pem` (run `commandcode-fleet ca` / `setup command-code-desktop`). Use a port redirect if not running as root. |
| Proxy: Command Code CLI ignores `COMMANDCODE_API_URL` | The CLI bundle only honors the override with `COMMANDCODE_SANDBOX=true`; also provide a dummy `COMMANDCODE_API_KEY` if it refuses to start without credentials. |
| Proxy: `/usage` empty | `features.usage` must be enabled; usage is recorded from successful generation responses. Enable `features.usage_poll` to also capture `/v1/usage/summary` snapshots. |
| Proxy: management CLI fails | Run `commandcode-fleet doctor` (add `--live` to check upstream auth/catalog/usage); pass `--token` (or set `COMMANDCODE_FLEET_CLIENT_TOKEN`) when client auth is enabled; use `--url` for a custom port. |
| Proxy: config changes not applied | Use `SIGHUP` or `POST /api/reload` for accounts/model map/token/pricing/event settings; listen ports and feature switches require restart. File/env/CLI-auth keys refresh per request automatically. |
| OpenCode: need proxy config snippet | Run `commandcode-fleet setup opencode`; add `--write` to register the native `commandcode-fleet` provider and 102 OpenAI-compatible models directly in config. Likewise `setup dsh|command-code|command-code-byok|command-code-desktop|claude|codex|gemini|ollama`. |
| Proxy: request rejected with 426 | WebSocket delta mode is unsupported; configure the client for full-context HTTP/SSE requests. |
| Both: requests still hit the same account after quota | Confirm the upstream returns a quota/429 error (not a 400); check the state file to see the classification. |

---

## Credits

- DSH provider base: [`jiesou/dsh-commandcode-go-provider`](https://github.com/jiesou/dsh-commandcode-go-provider) (MIT) — original DSH Command Code adapter and catalog scan; license retained in [`packages/dsh/LICENSE`](./packages/dsh/LICENSE).
- OpenCode Command Code provider: [`rashidrazak/opencode-cmd-provider`](https://github.com/rashidrazak/opencode-cmd-provider).
- OpenCode failover API inspiration: [`AB6162/opencode-multikey`](https://github.com/AB6162/opencode-multikey).

## License

MIT — see [`LICENSE`](./LICENSE). `packages/dsh` is a derivative of MIT-licensed `jiesou/dsh-commandcode-go-provider`; its upstream notice is kept in [`packages/dsh/LICENSE`](./packages/dsh/LICENSE).
