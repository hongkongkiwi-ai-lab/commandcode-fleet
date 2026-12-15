# multi-commandcode-provider

[![CI](https://github.com/hongkongkiwi-ai-lab/multi-commandcode-provider/actions/workflows/ci.yml/badge.svg)](https://github.com/hongkongkiwi-ai-lab/multi-commandcode-provider/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](./LICENSE)

**Multi-account Command Code provider plugins with sticky automatic failover — for both [OpenCode](https://opencode.ai) and [DeepSeek Harness (DSH)](https://github.com/jiesou/dsh-commandcode-go-provider).**

Command Code subscriptions have 5-hour and weekly windows and per-model plan gates. Instead of running dry on one account while another sits idle, these plugins drain one account at a time and rotate to the next healthy one automatically — same provider, same model, same settings, only the credential changes.

| Package | Harness | Status | Location |
|---|---|---|---|
| `opencode-multi-commandcode-provider` | OpenCode 2.x | Tested on OpenCode **2.5.1** | [`packages/opencode`](./packages/opencode) |
| `dsh-multi-commandcode-provider` | DeepSeek Harness 0.2.x / 0.3.x | Validated on DSH **0.2.1-rc.2** | [`packages/dsh`](./packages/dsh) |
| `multi-commandcode-proxy` (Rust) | Any OpenAI/Anthropic-compatible harness | Live-tested against Command Code Provider API | [`packages/proxy`](./packages/proxy) |

---

## Table of contents

- [Why](#why)
- [How failover works](#how-failover-works)
- [Failure handling](#failure-handling)
- [State files](#state-files)
- [OpenCode plugin](#opencode-plugin)
  - [Install](#opencode-install)
  - [Add Command Code accounts](#add-command-code-accounts)
  - [Usage](#opencode-usage)
  - [Configuration](#opencode-configuration)
- [DeepSeek Harness (DSH) plugin](#deepseek-harness-dsh-plugin)
  - [Install](#dsh-install)
  - [Configuration](#dsh-configuration)
  - [Legacy per-account routes](#legacy-per-account-routes)
- [Rust proxy (any harness)](#rust-proxy-any-harness)
- [Configuration reference](#configuration-reference)
- [Development](#development)
- [Compatibility & validation](#compatibility--validation)
- [Troubleshooting](#troubleshooting)
- [Credits](#credits)
- [License](#license)

---

## Why

Command Code lets one subscription call many models, but usage limits are account-wide and a plan gate (for example `MODEL_NOT_IN_PLAN`) can stop a request on one account. If you have two (or more) Command Code accounts:

- **Without failover** you manually switch credentials when one runs out — or a turn fails mid-session.
- **With this repo** the current account is used until it actually fails. The request is retried on the next healthy account with the exact same provider, model, base URL, headers and body. If a quota window resets later, you stay on the working account until *it* fails too, then wrap back around.

The plugins are deliberately thin: they own **account selection, failure classification and sticky state**; model catalogs, protocol translation, tools, reasoning effort and images remain with the harness's Command Code provider (`opencode-cmd-provider` for OpenCode, the DSH adapter in `packages/dsh`).

## How failover works

```text
request ──► sticky account A ──► 200 OK, stream output       (stay on A)
                    │
                    ├─► 429 quota window / 403 permission / 429 rate limit / 5xx
                    │        │
                    │        ├─ record account state (blocked / disabled / cooldown)
                    │        └─ retry the same request on account B (before any output)
                    │
                    └─► once A's window resets, stay on B until B fails ──► wrap to A
```

Rules:

- **Sticky drain, not round-robin.** The current account is preferred as long as it is healthy. A wrap only happens when the active account fails.
- **No replay after output.** Failover only happens before the first streamed chunk reaches the consumer. A partially streamed turn is surfaced as-is.
- **Same settings.** Only the `Authorization` header changes (OpenCode) or the connection/key pair passed to the adapter (DSH). Provider, model, reasoning effort, images, headers and body are untouched.
- **Account-wide quota blocks.** A quota window blocks that account for the window (default 5 hours when the upstream gives no reset time). This matches "use up one account, then switch".
- **Manual reset for disabled accounts.** Permission/auth failures disable the account until you reset it.

## Failure handling

| Failure | Detection | Action | Blocked for |
|---|---|---|---|
| Quota window (`fiveHour` / `weekly` / `daily` / `monthly` / billing) | `rateLimit.window` + `rateLimit.reset` in the error body, or `usage limit for your plan` / `5-hour` / `weekly` / `PREMIUM_CREDITS_EXHAUSTED` / `USAGE_EXCEEDED` text; OpenCode `provider.quota` / `402`; DSH `QUOTA`/`ACCOUNT_QUOTA` | Block the account and retry on the next one | Until `reset` (or default: 5h / 7d / 24h / 30d) |
| Permission / auth | `401`/`403`, OpenCode `provider.auth`, DSH `PERMISSION`/`AUTH`/`INVALID_CREDENTIAL`, `MODEL_NOT_IN_PLAN` | Disable the account and retry on the next one | Until manual reset |
| Rate limit (burst) | `429` without a quota window | Cooldown | 60s or `retry-after` |
| Server error | `5xx` / DSH `SERVER` | Cooldown | 60s |
| Missing credential | DSH `MISSING_CREDENTIAL` | Cooldown and try the next account | 60s |
| Invalid request / context window / abort / image offload | `400`, `ABORTED`, `TIMEOUT`, `CONTEXT_WINDOW_EXCEEDED`, `IMAGE_OFFLOAD_REQUIRED` | No failover — surfaced unchanged | — |

> **Note:** a `403 MODEL_NOT_IN_PLAN` disables the *account* for all models until reset, because the account cannot serve the requested plan-gated model. Use the OpenCode `commandcode_failover` tool (or edit/remove the DSH state file) to re-enable it.

## State files

Both harnesses store durable state under one cache root, with **separate files per harness** because account identifiers differ (`cred_…` credential IDs in OpenCode vs account keys in DSH):

| Harness | Default path |
|---|---|
| OpenCode | `~/.cache/multi-commandcode-provider/opencode/state.json` |
| DSH | `~/.cache/multi-commandcode-provider/dsh/state.json` |
| Rust proxy | `~/.cache/multi-commandcode-provider/proxy/state.json` |

Override the cache root with `XDG_CACHE_HOME`, or override the full state directory with `MULTI_COMMANDCODE_STATE_DIR`.

The files hold only credential IDs/labels, quota windows, cooldowns and disabled flags — **never API keys**. Writes are atomic (`tmp` + rename, mode `0600`) and skipped when nothing changed. OpenCode also reloads the file when another OpenCode process changes it; legacy paths (`~/.cache/opencode/commandcode-failover-state.json`, `~/.cache/dsh-multi-commandcode-provider/state.json`) are read as a fallback on first load.

---

## OpenCode plugin

`packages/opencode` → npm package `opencode-multi-commandcode-provider`.

### OpenCode install

**Requirements**

- OpenCode **2.x** (v2 plugin API; tested on 2.5.1)
- [`opencode-cmd-provider`](https://github.com/rashidrazak/opencode-cmd-provider) — provides the `commandcode` provider and its model catalog
- Two or more `commandcode` credentials saved in OpenCode

**1. Install the plugin**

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
opencode service restart   # or: opencode reload
```

**2. Add your Command Code accounts**

Use `/connect` in the TUI or the CLI, once per account:

```sh
opencode auth login commandcode
```

OpenCode stores multiple credentials for the same integration. Verify with:

```sh
opencode auth export     # shows both commandcode credentials (secrets included — redact before sharing)
opencode auth switch commandcode "CommandCode (account-2)"
```

The plugin picks the native active credential first, then drains on failure and keeps OpenCode's active credential in sync after a switch (so usage panels and `cmd_plan_summary` report the account actually serving traffic).

**3. Select a `commandcode` model** with `/models` and chat. The plugin strips the `[CMD] ` display prefix, so models appear as `Claude Fable 5`, `Muse Ember 1.1`, etc.

**Multiple providers (default: `commandcode`, `deepseek`)** — the same sticky failover works for any provider whose OpenCode integration stores API-key credentials and uses Bearer auth. Configure the provider list with the plugin options or environment:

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
# when loaded as a local file plugin (no options object)
MULTI_COMMANDCODE_PROVIDERS="commandcode,deepseek" opencode
```

The `commandcode_failover` tool accepts an optional `providerID` (defaults to `commandcode`).

### OpenCode usage

Nothing needs to be configured. Inspect or manage accounts with the `commandcode_failover` tool (ask the agent: *"call commandcode_failover status"*):

| Action | Arguments | Effect |
|---|---|---|
| `status` | — | Account health, current account, cooldowns/quota windows |
| `use` | `credentialID` or `label` | Make an account current (sticky) |
| `providerID` | optional on every action | Target a configured provider (default `commandcode`) |
| `enable` | `credentialID` or `label` | Re-enable a disabled account and clear its block |
| `disable` | `credentialID` or `label` | Remove an account from rotation |
| `reset` | optional `credentialID` / `label` | Clear disabled/cooldown/quota state for one or all accounts |

The plugin also provides:

- **Event-driven caches** — account list (30s TTL) and resolved keys (5m TTL) are cached and invalidated on `credential.*`, `integration.*`, `provider.*` events, so the per-request path is an in-memory lookup + header write.
- **Clean model names** — strips `[CMD] ` from `commandcode` model display names via `model.transform`.
- **Shared state reload** — picks up changes made by another OpenCode process (e.g. T3 Code's spawned server) within 2 seconds.
- **Bounded trackers** — per-session attempt/failure maps prune entries older than 1 hour.

### OpenCode configuration

Optional settings in `~/.config/opencode/opencode.json`:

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

The plugin itself has no required options. Optional plugin options / env:

| Setting | Default | Description |
|---|---|---|
| `options.providers` or `MULTI_COMMANDCODE_PROVIDERS` | `commandcode,deepseek` | Comma-separated OpenCode provider IDs to manage. Credentials must be stored for each provider; auth must be Bearer (`Authorization: Bearer …`). |
| `MULTI_COMMANDCODE_STATE_DIR` | `~/.cache/multi-commandcode-provider/opencode` | Override the state directory. |

`[CMD] ` name stripping applies to the `commandcode` provider only.

---

## DeepSeek Harness (DSH) plugin

`packages/dsh` → npm package `dsh-multi-commandcode-provider`. Bidirectional fork of [`jiesou/dsh-commandcode-go-provider`](https://github.com/jiesou/dsh-commandcode-go-provider) **0.1.16** (MIT), targeting DSH `>=0.2.0-rc.2 <0.4.0`, extended with pooled multi-account failover. Runtime shims cover the DSH 0.3 differences (`LlmError.fromFailure`, image target field names, credential validation); 0.3 was not live-tested in this repo yet.

What it keeps from upstream:

- Live model catalog scan from `https://api.commandcode.ai/provider/v1/models?view=client` (same catalog the official CLI reads): Go-plan models, input modalities, reasoning-effort levels.
- Streaming over the `/alpha/generate` gateway with the full message/tool/image/reasoning translation and `/alpha/generate` retry/idle watchdog.
- DSH credential seam (`~/.dsh/.credentials.yaml`), configurable provider entries and settings form.

What it adds:

- **Sticky failover pool** across accounts with the same error classification and persisted state as the OpenCode plugin.
- Configurable pooled route (`provider`, default `commandcode`) and display name (`displayName`), plus `failover: false` for upstream-style per-account routes.

### DSH install

**Requirements:** DSH `>=0.2.0-rc.2 <0.4.0` (validated on **0.2.1-rc.2**), Node `^22.19.0 || >=24.0.0`.

```sh
dsh plugin --profile web add file:./multi-commandcode-provider/packages/dsh
```

(Once published to npm: `dsh plugin --profile web add dsh-multi-commandcode-provider`.)

The package ships with its `cordis.patch.yml`, so it inserts itself into the profile layer stack as `commandcode-go-provider`.

### DSH configuration

**1. Credentials** in `~/.dsh/.credentials.yaml` (or via the profile's credential service):

```yaml
COMMANDCODE_API_KEY: "user_account_1_key"
COMMANDCODE_API_KEY_2: "user_account_2_key"
```

**2. Profile patch** — add the provider entry to your profile patch (for example `~/.dsh/profiles/web/cordis.patch.yml`):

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
    failover: true              # default — one pooled route with sticky failover
    # provider: commandcode     # pooled provider route id (default `commandcode`)
    # displayName: Command Code # picker label for the pooled route
    baseURL: https://api.commandcode.ai
    maxTokens: 64000
    defaultContextWindow: 1000000
    maxRequestImageBytes: 2097152
    http1: false
    # retryPolicy: { ... }      # DSH RetryPolicyConfig (per account override allowed)
```

With `failover: true` (the default), all accounts in `accounts` are pooled behind a single provider route (`provider`, default `commandcode`). The model picker shows that route once; requests drain accounts stickily with failover. The top-level fields above are shared defaults; every account may override `displayName`, `apiKeyEnv`, `baseURL`, `maxTokens`, `defaultContextWindow`, `maxRequestImageBytes` and `retryPolicy`.

**3. State:** `~/.cache/multi-commandcode-provider/dsh/state.json` (atomic write, `0600`). To re-enable an account disabled by a permission error, remove its entry from the state file — or delete the file — and reload the profile:

```sh
rm ~/.cache/multi-commandcode-provider/dsh/state.json
```

### Legacy per-account routes

Set `failover: false` to restore the upstream behaviour: each key in `accounts` becomes its own provider route (`main`, `backup`, …) with its own picker entry, sharing the scanned catalog. Useful if you want to pin specific models to specific accounts manually.

---

## Rust proxy (any harness)

`packages/proxy` → `multi-commandcode-proxy`. A standalone Rust binary (axum + tokio + reqwest, no Node runtime) that exposes OpenAI- and Anthropic-compatible endpoints backed by multiple Command Code Provider API accounts with the same sticky failover and state semantics. Use it for harnesses without a per-request credential hook: **Claude Code, Codex CLI, Cursor, Antigravity, Gemini CLI, Pi**, etc.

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

- `accounts[].apiKeyEnv` names an environment variable (never put raw keys in the file, though `apiKey` is accepted). Without a config file, `COMMANDCODE_API_KEYS="key1,key2"` (or `COMMANDCODE_API_KEY`) is used.
- CLI flags: `--config <path>`, `--state <path>`, `--help`, `--version`.
- Env: `MULTI_COMMANDCODE_PROXY_HOST`, `MULTI_COMMANDCODE_PROXY_PORT`, `MULTI_COMMANDCODE_STATE_DIR`, `XDG_CACHE_HOME`, `XDG_CONFIG_HOME`.
- State: `~/.cache/multi-commandcode-provider/proxy/state.json` (atomic `0600`, never contains keys).

### Endpoints

| Endpoint | Upstream | Notes |
|---|---|---|
| `POST /v1/chat/completions` | `/provider/v1/chat/completions` | OpenAI Chat Completions (streaming + non-streaming) |
| `POST /v1/messages` | `/provider/v1/messages` | Anthropic Messages (streaming + non-streaming) |
| `POST /v1/responses` | `/provider/v1/responses` | OpenAI Responses (pass-through) |
| `GET /v1/models` | `/provider/v1/models` | Model catalog |
| `GET /healthz` | — | Proxy + account health/current account (no secrets) |

Client credentials are ignored; the proxy substitutes the selected Command Code account key as `Authorization: Bearer …` and forwards `content-type`, `anthropic-version`, `anthropic-beta`, `openai-beta` and `accept`. Failover happens before any response body is streamed; a non-2xx response is classified, recorded and retried on the next account.

### Point a harness at it

```sh
# Claude Code (posts /v1/messages)
ANTHROPIC_BASE_URL=http://127.0.0.1:8787 ANTHROPIC_API_KEY=dummy claude

# Codex / OpenAI-compatible clients
OPENAI_BASE_URL=http://127.0.0.1:8787/v1 OPENAI_API_KEY=dummy codex
```

Cursor / other custom OpenAI providers: base URL `http://127.0.0.1:8787/v1`, any non-empty API key.

### Scope & limitations

- **Provider API accounts only.** The proxy forwards to Command Code's Provider API (`/provider/v1/...`, which supports both OpenAI `/chat/completions`, `/responses` and Anthropic `/messages` for plans with API access). A Go-only plan gets `403 upgrade_required`, which is surfaced unchanged (not treated as a permission failure, so the account is **not** disabled). Use the OpenCode or DSH plugins, which speak `/alpha/generate`, for those plans.
- The proxy binds `127.0.0.1:8787` with **no client auth** by default; don't expose it publicly.
- Streaming is forwarded chunk-by-chunk without re-buffering; mid-stream upstream errors end the client stream (no replay after output).

---

## Configuration reference

### DSH `config` fields

| Field | Type | Default | Description |
|---|---|---|---|
| `accounts` | object | `{}` | Named accounts. Each key becomes a pool member (failover on) or provider route (failover off). Empty = one synthetic account from top-level fields. |
| `failover` | boolean | `true` | Pool all accounts behind one route with sticky failover. `false` = one route per account (upstream behaviour). |
| `provider` | string | `commandcode` | Provider route id for the pooled failover provider. |
| `displayName` | string | `Command Code` / `Command Code Go` | Picker label. Default is `Command Code` when pooling multiple accounts, `Command Code Go` otherwise. |
| `apiKeyEnv` | credential ref | `COMMANDCODE_API_KEY` | Default credential reference for accounts without their own. |
| `baseURL` | URL | `https://api.commandcode.ai` | Gateway base URL (`/alpha/generate` appended). |
| `maxTokens` | number | `64000` | Default per-request output cap. |
| `defaultContextWindow` | number | `1000000` | Fallback context capacity when a model has no catalog value. |
| `maxRequestImageBytes` | number | `2097152` (2 MiB) | Inline base64 image budget per request before the harness offloads the oldest images. |
| `retryPolicy` | object | DSH default | Provider-owned retry policy (per-account overrides supported). |
| `http1` | boolean | `false` | Send gateway traffic over HTTP/1.1 (avoids Cloudflare HTTP/2 `ENHANCE_YOUR_CALM` bursts; turns them into readable 429s). |

Per-account fields: `displayName`, `apiKeyEnv`, `baseURL`, `maxTokens`, `defaultContextWindow`, `maxRequestImageBytes`, `retryPolicy`.

### OpenCode plugin

| Setting | Default | Description |
|---|---|---|
| `providers.commandcode.settings.maxRetries` | `2` | Upstream `opencode-cmd-provider` retry count on the same key before surfacing an error to failover. `0` rotates fastest on burst 429s. |
| `MULTI_COMMANDCODE_STATE_DIR` | `~/.cache/multi-commandcode-provider/opencode` | Override the state directory. |

The plugin hard-codes the `commandcode` provider and its two saved API-key credentials; no per-account configuration is needed.

---

## Development

This is a pnpm workspace monorepo:

```text
multi-commandcode-provider/
├── packages/
│   ├── opencode/          # OpenCode v2 plugin (plain ESM JS, zero runtime deps)
│   │   ├── index.js
│   │   └── package.json
│   ├── proxy/             # Rust proxy for any OpenAI/Anthropic-compatible harness
│   │   ├── Cargo.toml
│   │   ├── src/
│   │   │   ├── config.rs
│   │   │   ├── classify.rs
│   │   │   ├── pool.rs
│   │   │   ├── server.rs
│   │   │   └── main.rs
│   │   └── tests/proxy.rs
│   └── dsh/               # DSH 0.2.x/0.3.x provider (TypeScript → lib/)
│       ├── src/
│       │   ├── failover.ts   # sticky pool, classification, persisted state
│       │   ├── adapter.ts    # LlmAdapter + /alpha/generate transport + failover loop
│       │   ├── index.ts      # Cordis plugin, config schema, route registration
│       │   ├── models.ts     # live Go catalog scan
│       │   └── protocol.ts   # /alpha/generate wire translation
│       ├── lib/              # built output (committed for git/file installs)
│       ├── test/failover.test.mjs
│       ├── cordis.patch.yml
│       └── package.json
├── .github/workflows/ci.yml
├── pnpm-workspace.yaml
├── package.json
└── README.md
```

```sh
pnpm install
pnpm check            # build DSH + run tests + syntax-check OpenCode

pnpm build            # build packages/dsh (tsc)
pnpm test             # DSH unit tests + OpenCode syntax check
pnpm proxy:test       # cargo test (Rust proxy unit + integration tests)
pnpm proxy:build      # cargo build --release
pnpm check:all        # pnpm check + pnpm proxy:test
pnpm --filter dsh-multi-commandcode-provider test
pnpm --filter opencode-multi-commandcode-provider check
```

- `packages/dsh/lib` is committed so `dsh plugin add file:…` / git installs work without a build step; run `pnpm build` after editing `src/`.
- `packages/proxy` is a standalone Rust crate (`cargo test`); its build output lives in `packages/proxy/target/` (gitignored).
- CI runs the same checks on every push/PR.
- When publishing to npm: `npm publish --workspace packages/opencode` and `npm publish --workspace packages/dsh` (or `pnpm publish --filter ...`).

---

## Compatibility & validation

| Target | Version | Validation |
|---|---|---|
| OpenCode | 2.5.1 | Live plugin load + Command Code request; sticky quota rotation; 403 permission disable; `commandcode_failover` tool; clean model names in OpenCode and T3 Code. |
| DSH | 0.2.1-rc.2 | Package installs into an isolated profile, appears in `--dump-config` / `--dump-config-schema` with the new config fields, module imports cleanly, build + failover unit tests pass. Live DSH model requests are not part of the automated validation. DSH 0.3 has runtime shims (`llmFailure`, image target fields, key validation) and a widened peer range; not live-tested yet. |
| Rust proxy | Command Code Provider API | `cargo test` (5 unit + 1 integration failover test) and a live `POST /v1/chat/completions`, `GET /v1/models`, `GET /healthz` run against Command Code with two saved accounts. |
| OpenCode package | Node ≥ 22 | `node --check` in CI. |
| DSH package | Node `^22.19.0 \|\| >=24.0.0` | `tsc` build + `node --test` in CI. |

---

## Troubleshooting

| Symptom | Fix |
|---|---|
| OpenCode: plugin loads but no failover | Confirm the `commandcode` provider plugin (`opencode-cmd-provider`) is installed and at least two `commandcode` credentials exist (`opencode auth export`). Run the `commandcode_failover` tool with `{"action":"status"}`. |
| OpenCode: an account got disabled after trying a model | `MODEL_NOT_IN_PLAN`/403 disables the account until reset. Run `commandcode_failover` with `{"action":"reset","credentialID":"…"}` or `{"action":"reset"}` for all accounts. |
| OpenCode: state seems stale after editing the JSON | State is cached with a 2s reload check; use `commandcode_failover status` (forces a refresh) or restart the service. Manual edits are safe — the file is re-read when its mtime changes. |
| OpenCode: model names still show `[CMD] ` | Ensure only `multi-commandcode-provider` is active and reload (`opencode service restart`). Old split local plugin files can be removed. |
| DSH: no models / initial scan failed | The catalog endpoint must be reachable; the plugin keeps the previous catalog when a scan fails and logs a warning. Check `https://api.commandcode.ai/provider/v1/models?view=client`. |
| DSH: account stuck disabled | Remove its entry or the file at `~/.cache/multi-commandcode-provider/dsh/state.json`, then reload the profile. |
| DSH: plugin not picked up | Confirm `dsh` is `0.2.x` (the package targets `>=0.2.0-rc.2 <0.3`), the profile has the plugin installed and its `cordis.patch.yml` layer is composed (`dsh --profile web --dump-config`). |
| Both: requests still hit the same account after a quota error | Quota errors from Command Code should include a window/limit message; check that the failure surfaces as a quota/429 response rather than a `400`. The first failure is retried on the next account in the same request. |

---

## Credits

- DSH provider base: [`jiesou/dsh-commandcode-go-provider`](https://github.com/jiesou/dsh-commandcode-go-provider) (MIT) — original DSH Command Code adapter and catalog scan. The DSH package retains the upstream license in [`packages/dsh/LICENSE`](./packages/dsh/LICENSE).
- OpenCode Command Code provider: [`rashidrazak/opencode-cmd-provider`](https://github.com/rashidrazak/opencode-cmd-provider).
- OpenCode failover API inspiration: [`AB6162/opencode-multikey`](https://github.com/AB6162/opencode-multikey).

## License

MIT — see [`LICENSE`](./LICENSE). `packages/dsh` is a derivative of MIT-licensed `jiesou/dsh-commandcode-go-provider`; its upstream notice is kept in [`packages/dsh/LICENSE`](./packages/dsh/LICENSE).
