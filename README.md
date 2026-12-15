# multi-commandcode-provider

[![CI](https://github.com/hongkongkiwi-ai-lab/multi-commandcode-provider/actions/workflows/ci.yml/badge.svg)](https://github.com/hongkongkiwi-ai-lab/multi-commandcode-provider/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](./LICENSE)
[![OpenCode 2.x](https://img.shields.io/badge/OpenCode-2.x-111111)](https://opencode.ai)
[![DeepSeek Harness](https://img.shields.io/badge/DSH-0.2.x%20%7C%200.3.x-4d6bfe)](https://github.com/jiesou/dsh-commandcode-go-provider)
[![Rust](https://img.shields.io/badge/proxy-Rust-orange)](./packages/proxy)

**Use every Command Code account you pay for — sticky automatic failover across accounts for OpenCode, DeepSeek Harness (DSH), and any OpenAI/Anthropic-compatible CLI.**

Command Code subscriptions have 5-hour and weekly windows and per-model plan gates. Rather than running one account dry while others sit idle, these packages drain the **current** account until it fails, then rotate to the next healthy account with the same provider, model, endpoint, headers and body — only the credential changes.

| Package | Harness | Runtime | Status |
|---|---|---|---|
| [`opencode-multi-commandcode-provider`](./packages/opencode) | OpenCode 2.x (incl. T3 Code's OpenCode driver) | ESM JS (no runtime deps) | Tested on OpenCode **2.5.1** |
| [`dsh-multi-commandcode-provider`](./packages/dsh) | DeepSeek Harness `>=0.2.0-rc.2 <0.4.0` | TypeScript → Node | Validated on DSH **0.2.1-rc.2** (0.3 shims included) |
| [`multi-commandcode-proxy`](./packages/proxy) | Any OpenAI/Anthropic-compatible client: Claude Code, Codex, Cursor, Antigravity, Gemini CLI, Pi, … | Rust binary | Live-tested on Command Code Provider API |

---

## Quick start

| You use… | Do this |
|---|---|
| **OpenCode** | Add two `commandcode` credentials, install the plugin (symlink `packages/opencode/index.js` or `opencode plugin add opencode-multi-commandcode-provider`), reload. |
| **DeepSeek Harness** | `dsh plugin --profile web add file:.../packages/dsh`, put `accounts` in your profile patch, add keys to `~/.dsh/.credentials.yaml`. |
| **Claude Code / Codex / Cursor / other** | `cd packages/proxy && cargo build --release`, configure `proxy.json`, run the proxy, point `ANTHROPIC_BASE_URL` or `OPENAI_BASE_URL` at `http://127.0.0.1:8787`. |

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

## Why

- **Command Code quota is account-wide.** One account hits its 5-hour or weekly window; another may still be full. These packages keep using the healthy account and wrap back when it finally fails too.
- **Plan gates are common.** A `403 MODEL_NOT_IN_PLAN` or auth failure on one account is detected, the account is disabled, and the request retries on the next one (if no output has streamed yet).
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
| Permission / auth | `401` / `403`, OpenCode `provider.auth`, DSH `PERMISSION` / `AUTH` / `INVALID_CREDENTIAL`, `MODEL_NOT_IN_PLAN` | Disable account, retry on the next one | Until manual reset |
| Rate limit (burst) | `429` without a quota window | Cooldown | 60s or `retry-after` |
| Server error | `5xx` / DSH `SERVER` | Cooldown | 60s |
| Missing credential | DSH `MISSING_CREDENTIAL` | Cooldown, try the next account | 60s |
| Invalid request / context window / abort / image offload | `400`, `ABORTED`, `TIMEOUT`, `CONTEXT_WINDOW_EXCEEDED`, `IMAGE_OFFLOAD_REQUIRED` | No failover — surfaced unchanged | — |
| Proxy: Go-plan `403 upgrade_required` | Upstream Provider API gate | Surfaced unchanged, **not** disabled (use OpenCode/DSH plugins for `/alpha/generate`) | — |

> A `403 MODEL_NOT_IN_PLAN` disables the *account* for all models until reset, because that account cannot serve the plan-gated model. Re-enable it with the OpenCode `commandcode_failover` tool, or remove its entry in the DSH/proxy state file.

## State files

Both harnesses and the proxy keep durable state under one cache root with **separate files per harness** (account identifiers differ: OpenCode `cred_…` credential IDs vs DSH account keys vs proxy account IDs):

| Target | Default path |
|---|---|
| OpenCode | `~/.cache/multi-commandcode-provider/opencode/state.json` |
| DSH | `~/.cache/multi-commandcode-provider/dsh/state.json` |
| Rust proxy | `~/.cache/multi-commandcode-provider/proxy/state.json` |

Override the cache root with `XDG_CACHE_HOME`, or the full state directory with `MULTI_COMMANDCODE_STATE_DIR`.

State contains only credential IDs/labels, quota windows, cooldowns and disabled flags — **never API keys**. Writes are atomic (`tmp` + rename, mode `0600`) and skipped when nothing changed. OpenCode also reloads the file when another OpenCode process changes it; legacy paths (`~/.cache/opencode/commandcode-failover-state.json`, `~/.cache/dsh-multi-commandcode-provider/state.json`) are read as fallback on first load.

---

## OpenCode plugin

`packages/opencode` → npm `opencode-multi-commandcode-provider`.

### Install

**Requirements**

- OpenCode **2.x** (v2 plugin API; tested on 2.5.1)
- [`opencode-cmd-provider`](https://github.com/rashidrazak/opencode-cmd-provider) — provides the `commandcode` provider and catalog
- At least two `commandcode` API-key credentials saved in OpenCode

Once published to npm:

```sh
opencode plugin add opencode-multi-commandcode-provider
```

From a local checkout (OpenCode 2.5.x local plugin discovery):

```sh
git clone https://github.com/hongkongkiwi-ai-lab/multi-commandcode-provider.git
ln -sf "$PWD/multi-commandcode-provider/packages/opencode/index.js" \
  ~/.config/opencode/plugins/multi-commandcode-provider.js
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
      "package": "opencode-multi-commandcode-provider",
      "options": { "providers": ["commandcode", "deepseek", "zai-coding-plan"] }
    }
  ]
}
```

```sh
# local file plugin (no options object): use the environment
MULTI_COMMANDCODE_PROVIDERS="commandcode,deepseek" opencode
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
| `options.providers` / `MULTI_COMMANDCODE_PROVIDERS` | `commandcode,deepseek` | Provider IDs to manage. Credentials must exist for each provider; auth must be Bearer. |
| `MULTI_COMMANDCODE_STATE_DIR` | `~/.cache/multi-commandcode-provider/opencode` | Override state directory. |

`[CMD] ` name stripping applies to `commandcode` only.

---

## DeepSeek Harness (DSH) plugin

`packages/dsh` → npm `dsh-multi-commandcode-provider`. Bidirectional fork of [`jiesou/dsh-commandcode-go-provider`](https://github.com/jiesou/dsh-commandcode-go-provider) **0.1.16** (MIT), targeting DSH `>=0.2.0-rc.2 <0.4.0`, extended with pooled multi-account failover. Runtime shims cover DSH 0.3 differences (`LlmError.fromFailure`, image target field spellings, credential validation); 0.3 is not live-tested yet.

Kept from upstream:

- Live Go catalog scan from `https://api.commandcode.ai/provider/v1/models?view=client` (plan membership, input modalities, reasoning efforts).
- `/alpha/generate` streaming with full message/tool/image/reasoning translation, retry ladder and idle watchdog.
- DSH credential seam, configurable provider entries, and settings form.

Added:

- **Sticky failover pool** across accounts with the same error classification and persisted state.
- Configurable pooled route (`provider`, default `commandcode`) and `displayName`, plus `failover: false` for upstream per-account routes.

### Install

**Requirements:** DSH `>=0.2.0-rc.2 <0.4.0` (validated on **0.2.1-rc.2**), Node `^22.19.0 || >=24.0.0`.

```sh
dsh plugin --profile web add file:./multi-commandcode-provider/packages/dsh
# or once published: dsh plugin --profile web add dsh-multi-commandcode-provider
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
  name: dsh-multi-commandcode-provider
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
rm ~/.cache/multi-commandcode-provider/dsh/state.json
```

Then reload the profile.

---

## Rust proxy (any harness)

`packages/proxy` → `multi-commandcode-proxy`. A standalone Rust binary (axum + tokio + reqwest, no Node runtime) exposing OpenAI- and Anthropic-compatible endpoints over multiple Command Code Provider API accounts with the same sticky failover and state semantics. Use it for harnesses without per-request credential hooks: **Claude Code, Codex CLI, Cursor, Antigravity, Gemini CLI, Pi**, etc.

### Build & run

```sh
cd packages/proxy
cargo build --release
./target/release/multi-commandcode-proxy --config ~/.config/multi-commandcode-provider/proxy.json
```

Config (`~/.config/multi-commandcode-provider/proxy.json`):

```json
{
  "base_url": "https://api.commandcode.ai",
  "host": "127.0.0.1",
  "port": 8787,
  "http1": false,
  "accounts": [
    { "id": "main", "label": "Command Code 1", "apiKeyEnv": "COMMANDCODE_API_KEY" },
    { "id": "backup", "label": "Command Code 2", "apiKeyEnv": "COMMANDCODE_API_KEY_2" }
  ]
}
```

- `accounts[].apiKeyEnv` names an environment variable (recommended). `apiKey` is accepted but not recommended.
- Without a config file: `COMMANDCODE_API_KEYS="key1,key2"` or `COMMANDCODE_API_KEY`.
- CLI flags: `--config <path>`, `--state <path>`, `--help`, `--version`.
- Env: `MULTI_COMMANDCODE_PROXY_HOST`, `MULTI_COMMANDCODE_PROXY_PORT`, `MULTI_COMMANDCODE_STATE_DIR`, `XDG_CACHE_HOME`, `XDG_CONFIG_HOME`.
- State: `~/.cache/multi-commandcode-provider/proxy/state.json`.

### Endpoints

| Endpoint | Upstream | Notes |
|---|---|---|
| `POST /v1/chat/completions` | `/provider/v1/chat/completions` | OpenAI Chat Completions (streaming + non-streaming) |
| `POST /v1/messages` | `/provider/v1/messages` | Anthropic Messages (streaming + non-streaming) |
| `POST /v1/responses` | `/provider/v1/responses` | OpenAI Responses (pass-through) |
| `GET /v1/models` | `/provider/v1/models` | Model catalog |
| `GET /healthz` | — | Proxy + account health/current account (no secrets) |

Client credentials are ignored; the proxy substitutes the selected account key as `Authorization: Bearer …` and forwards `content-type`, `anthropic-version`, `anthropic-beta`, `openai-beta`, `accept`. Failover happens before any response body is streamed.

### Point a harness at it

```sh
# Claude Code (posts /v1/messages)
ANTHROPIC_BASE_URL=http://127.0.0.1:8787 ANTHROPIC_API_KEY=dummy claude

# Codex / OpenAI-compatible clients
OPENAI_BASE_URL=http://127.0.0.1:8787/v1 OPENAI_API_KEY=dummy codex
```

Cursor / custom OpenAI providers: base URL `http://127.0.0.1:8787/v1`, any non-empty API key.

### Scope & limitations

- **Provider API accounts only.** The proxy forwards to `/provider/v1/...` (OpenAI `/chat/completions`, `/responses` and Anthropic `/messages` for plans with Provider API access). A Go-only plan returns `403 upgrade_required`, surfaced unchanged and not treated as a failure (use the OpenCode/DSH plugins which speak `/alpha/generate` for those plans).
- Binds `127.0.0.1:8787` with **no client auth** by default; don't expose it publicly.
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
| `base_url` | URL | `https://api.commandcode.ai` | Command Code root (`/provider/v1/...` appended). |
| `host` | string | `127.0.0.1` | Bind host. |
| `port` | number | `8787` | Bind port. |
| `http1` | boolean | `false` | Use HTTP/1.1 for upstream connections. |
| `accounts` | array | required (or env keys) | `{ id, label?, apiKeyEnv? , apiKey? }` entries. |

---

## Security model

- **No keys in state files.** State stores only account IDs/labels, quota windows, cooldowns and disabled flags; files are atomic and mode `0600`.
- **No keys in logs or tool output.** Error messages redact `user_***` and `Bearer ***`; the OpenCode tool and proxy `/healthz` never expose credentials.
- **Credential sources.**
  - OpenCode: credentials stay in OpenCode's credential store, resolved via host APIs.
  - DSH: credentials stay in `~/.dsh/.credentials.yaml` / the DSH credential service.
  - Rust proxy: accounts reference environment variables (`apiKeyEnv`); client-supplied credentials are ignored and replaced with the selected account key.
- **Proxy exposure.** Binds `127.0.0.1:8787` by default with **no client authentication**. Put an authenticating proxy in front if you bind elsewhere.
- **Never commit API keys.** Use environment/credential references; see [`SECURITY.md`](./SECURITY.md).

---

## Development

pnpm workspace monorepo + one Rust crate:

```text
multi-commandcode-provider/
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
│       ├── src/               # config, classify, pool, server, main
│       └── tests/proxy.rs
├── .github/
│   ├── workflows/ci.yml       # Node 22/24 + Rust fmt/clippy/test
│   ├── workflows/release.yml  # tag-driven npm + cargo publish
│   └── dependabot.yml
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
| **Cargo tests** | Rust classifier/pool unit tests + mock-upstream integration failover test. |
| **CI** (`.github/workflows/ci.yml`) | Node 22/24: `pnpm install --frozen-lockfile`, `pnpm check`, verify committed DSH `lib/`; Rust: fmt, clippy, `cargo test --locked`. |
| **Release** (`.github/workflows/release.yml`) | On a `v*` tag (or manual dispatch): publishes both npm packages and the Rust crate. Requires `NPM_TOKEN` and `CARGO_REGISTRY_TOKEN` secrets. |
| **Dependabot** | Weekly grouped npm, cargo, and GitHub Actions updates. |
| **Templates** | PR template, bug report and feature request issue forms. |

---

## Compatibility & validation

| Target | Version | Validation |
|---|---|---|
| OpenCode | 2.5.1 | Live plugin load + Command Code request; sticky quota rotation; 403 permission disable; `commandcode_failover` tool; clean model names in OpenCode and T3 Code; multi-provider hooks (`commandcode`, `deepseek`) register cleanly. |
| DSH | 0.2.1-rc.2 | Installs into an isolated profile, appears in `--dump-config` / `--dump-config-schema`, module imports cleanly, build + config/failover unit tests pass. DSH 0.3 has runtime shims and a widened peer range; not live-tested. |
| Rust proxy | Command Code Provider API | `cargo test` (5 unit + 1 integration failover test) and a live `POST /v1/chat/completions` → `OK`, `GET /v1/models`, `GET /healthz` with two saved accounts. |
| CI | Node 22 / 24, Rust stable | All checks in `.github/workflows/ci.yml`. |

---

## Troubleshooting

| Symptom | Fix |
|---|---|
| OpenCode: no failover | Confirm `opencode-cmd-provider` is installed and ≥2 `commandcode` credentials exist (`opencode auth export`). Run `commandcode_failover` with `{"action":"status"}`. |
| OpenCode: account disabled after a model request | `MODEL_NOT_IN_PLAN`/403 disables the account until reset. Run `commandcode_failover` with `{"action":"reset"}` (or `credentialID`). |
| OpenCode: state seems stale after manual edits | State reloads when mtime changes (checked every 2s); `status` forces a refresh, or restart the service. |
| OpenCode: `[CMD] ` still showing | Ensure only `multi-commandcode-provider` is active, remove old split local plugin files, reload (`opencode service restart`). |
| OpenCode: hooks not firing for a provider | Check its auth is Bearer; providers default to `commandcode,deepseek` — set `MULTI_COMMANDCODE_PROVIDERS` / `options.providers`. |
| DSH: no models / initial scan failed | Catalog endpoint (`https://api.commandcode.ai/provider/v1/models?view=client`) unreachable; the plugin keeps the previous catalog and logs a warning. |
| DSH: account stuck disabled | Remove its entry or file at `~/.cache/multi-commandcode-provider/dsh/state.json` and reload the profile. |
| DSH: plugin not picked up | Confirm DSH is in `>=0.2.0-rc.2 <0.4.0`, package installed in the profile, and `cordis.patch.yml` composed (`dsh --profile web --dump-config`). |
| Proxy: `403 upgrade_required` | Account is Go-only (no Provider API access). Use the OpenCode or DSH plugin for `/alpha/generate`, or add a Provider-API plan account. |
| Proxy: all accounts cooling down | Check `/healthz`; either wait for reset or delete the proxy state file to reset. |
| Both: requests still hit the same account after quota | Confirm the upstream returns a quota/429 error (not a 400); check the state file to see the classification. |

---

## Credits

- DSH provider base: [`jiesou/dsh-commandcode-go-provider`](https://github.com/jiesou/dsh-commandcode-go-provider) (MIT) — original DSH Command Code adapter and catalog scan; license retained in [`packages/dsh/LICENSE`](./packages/dsh/LICENSE).
- OpenCode Command Code provider: [`rashidrazak/opencode-cmd-provider`](https://github.com/rashidrazak/opencode-cmd-provider).
- OpenCode failover API inspiration: [`AB6162/opencode-multikey`](https://github.com/AB6162/opencode-multikey).

## License

MIT — see [`LICENSE`](./LICENSE). `packages/dsh` is a derivative of MIT-licensed `jiesou/dsh-commandcode-go-provider`; its upstream notice is kept in [`packages/dsh/LICENSE`](./packages/dsh/LICENSE).
