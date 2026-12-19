# Changelog

All notable changes to this repository are documented here. The project follows [Semantic Versioning](https://semver.org/).

## [0.3.0] - 2026-12-20

### Added

- Offer a prefilled GitHub issue when a Rust panic escapes the CLI. Review the draft before submitting. Panic messages and backtraces stay out of the link.
- Save a local crash report and suppress interactive prompts in proxy server mode.

## [0.2.0] - 2026-12-17

### Changed

- Renamed the project to **commandcode-fleet**: GitHub repo `hongkongkiwi-ai-lab/commandcode-fleet`, packages `commandcode-fleet-opencode` / `commandcode-fleet-dsh` / `commandcode-fleet-proxy`, CLI binary `commandcode-fleet`, env vars `COMMANDCODE_FLEET_*`, state/config paths `~/.cache/commandcode-fleet` / `~/.config/commandcode-fleet`.

### Added

- Rust proxy protocol modes for **Gemini** (`/v1beta/models/...:generateContent`, streaming SSE, `countTokens`, model list) and **Ollama** (`/api/chat`, `/api/generate`, `/api/tags`, `/api/version`).
- **Native Command Code passthrough listener** (default `:8788`) with route-aware policy: pooled failover for generation, current-account pinning for metadata, untouched credentials for auth routes, and no retry/replay for side-effect/telemetry paths.
- **Usage ledger**: per-account token totals parsed from OpenAI/Anthropic/Gemini/Ollama/native responses, `GET /usage`, and optional `usage_poll` snapshots from `/v1/usage/summary`.
- Per-feature switches (`anthropic`, `openai`, `gemini`, `ollama`, `native`, `usage`, `usage_poll`, `all`) via config `features`, `COMMANDCODE_FLEET_FEATURES`, and CLI `--enable` / `--disable`; CLI `--host`, `--port`, `--native-host`, `--native-port`.
- Anthropic `POST /v1/messages/count_tokens`, OpenAI `GET /v1/models/{model}`, `POST /v1/embeddings`, and query-string preservation on protocol endpoints.
- Ollama polish: `/api/show`, `/api/embed`, `/api/embeddings`, richer `/api/tags` details, base64 image MIME sniffing, model mapping, and Ollama-shaped error responses.
- Gemini polish: model mapping, Gemini-shaped model-list errors, non-SSE streaming collected into a JSON array, tool/image coverage tests.
- Native proxy hardening: `/v1/namespaces`, `/v1/notices`, `/provider/v1/systemone` route coverage, cookie/Set-Cookie isolation on non-auth routes, `native_audit` route logging, optional `client_token` auth middleware (health/dashboard public, `x-proxy-token` local-only).
- `warp` launcher (`commandcode-fleet warp -- <client>`) setting all client proxy env vars like pxpipe-style zero-config setup; live HTML dashboard at `GET /`.
- Batched usage persistence (25 requests / 5 s + flush on drop) and testable `poll_usage_once`.
- OpenCode plugin `proxyUrl`/`proxyToken` mode and DSH `proxyUrl` mode delegating accounts/usage to the native listener.
- **Management API + CLI**: `/api/status`, `/api/accounts`, `/api/usage`, account `use/enable/disable/reset`, `/metrics` Prometheus endpoint; `commandcode-fleet status|accounts|usage|metrics|doctor|init|stats` and `warp --auto-start`.
- **Observability/cost**: append-only `events.jsonl`, offline `stats` command by account/model/mode with optional `pricing` cost estimates.
- **Routing/edge**: session affinity (24h), per-account `models` allowlists, model-scoped `MODEL_NOT_IN_PLAN` blocks across Rust/OpenCode/DSH, inbound gzip/deflate/zstd decoding, WebSocket 426 handling, configurable stream idle timeout, `apiKeyFile` + CLI auth auto-discovery.
- **OpenCode/DSH**: OpenCode tool `usage`/`health`/`dashboard` actions and embedded response usage tracking; DSH model-scoped blocks.
- **Packaging**: Dockerfile/compose, systemd/launchd templates, release binary builds for Linux/macOS/Windows; harness recipes and expanded docs.
- Full proxy mode/endpoint/feature documentation in `packages/proxy/README.md` and the root README.
- Distribution: `commandcode-fleet-cli` npx launcher package, Homebrew formula template, event-log rotation, separate reasoning-token pricing, and DSH embedded usage totals.
- **Reliability & ops**: first-chunk streaming error detection/failover via a replayable stream guard across protocol, Gemini, Ollama, and native streams; per-model usage breakdown in the pool ledger and `GET /usage`; env/file/CLI-auth credential keys re-resolved per request; `SIGHUP` + `POST /api/reload` hot config/account reload; `setup <client>` config printer; `doctor --live` upstream checks; env-gated live endpoint tests; dashboard account action buttons; release SHA-256 checksums and Docker build CI.
- **Native client integration & HTTPS interception**: `features.mitm` local CA + TLS listener (`mitm_host`/`mitm_port`, `--mitm-host`/`--mitm-port`, `COMMANDCODE_FLEET_MITM_*`, `commandcode-fleet ca`, `setup command-code-desktop`) with persistent CA, HTTP/1.1 + HTTP/2 ALPN, and live-verified credential swapping; `setup opencode --write` merges a native OpenCode custom provider with fetched models and backup (verified on OpenCode 2.5.1); `setup command-code-byok --write` merges a native Command Code BYOK provider into `~/.commandcode/providers.json`; `COMMAND_CODE_API_KEY` env alias.
- **Auth/model findings & release hardening**: confirmed Command Code auth is API-key only (no refresh token/OAuth refresh endpoint); live endpoint checks verified models, usage summary, chat/tools, streaming, and `/v1/whoami` swap, and confirmed upstream 404s for embeddings and `messages/count_tokens`; release workflow now skips npm/cargo publish when registry secrets are absent instead of failing.

## [0.1.0] - 2026-12-16

### Added

- `commandcode-fleet-opencode` — OpenCode plugin with sticky multi-account failover across configurable providers (default `commandcode`, `deepseek`), event-invalidated credential caches, shared state reload, management tool (`commandcode_failover`), and `[CMD] ` model-name cleanup.
- `commandcode-fleet-dsh` — multi-account Command Code Go provider for DeepSeek Harness (fork of `jiesou/dsh-commandcode-go-provider` 0.1.16), with pooled sticky failover, configurable pooled route, persisted state, DSH 0.2/0.3 runtime shims, and unit tests.
- `commandcode-fleet-proxy` (CLI `commandcode-fleet`) — Rust binary exposing OpenAI-, Anthropic-, Gemini- and Ollama-compatible endpoints over multiple Command Code Provider API accounts with sticky failover, `/healthz`, config/env accounts, and unit + integration tests.
- Unified per-harness state under `~/.cache/commandcode-fleet/{opencode,dsh,proxy}/state.json` with legacy OpenCode path fallback.
- pnpm workspace tooling, Biome lint/format, rustfmt/clippy, CI (Node 22/24 + Rust), release workflow, dependabot, and issue/PR templates.
