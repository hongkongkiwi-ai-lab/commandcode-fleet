# Changelog

All notable changes to this repository are documented here. The project follows [Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.1.0] - 2026-12-16

### Added

- `opencode-multi-commandcode-provider` — OpenCode plugin with sticky multi-account failover across configurable providers (default `commandcode`, `deepseek`), event-invalidated credential caches, shared state reload, management tool (`commandcode_failover`), and `[CMD] ` model-name cleanup.
- `dsh-multi-commandcode-provider` — multi-account Command Code Go provider for DeepSeek Harness (fork of `jiesou/dsh-commandcode-go-provider` 0.1.16), with pooled sticky failover, configurable pooled route, persisted state, DSH 0.2/0.3 runtime shims, and unit tests.
- `multi-commandcode-proxy` — Rust binary exposing OpenAI- and Anthropic-compatible endpoints over multiple Command Code Provider API accounts with sticky failover, `/healthz`, config/env accounts, and unit + integration tests.
- Unified per-harness state under `~/.cache/multi-commandcode-provider/{opencode,dsh,proxy}/state.json` with legacy OpenCode path fallback.
- pnpm workspace tooling, Biome lint/format, rustfmt/clippy, CI (Node 22/24 + Rust), release workflow, dependabot, and issue/PR templates.
