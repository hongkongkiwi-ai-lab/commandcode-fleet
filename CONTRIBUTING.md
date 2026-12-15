# Contributing

Thanks for helping improve multi-commandcode-provider.

## Setup

Requirements: Node 22/24, pnpm 11, Rust stable (with rustfmt + clippy).

```sh
pnpm install
```

## Repository layout

| Path | Description |
|---|---|
| `packages/opencode` | OpenCode v2 plugin (plain ESM JavaScript, no runtime deps) |
| `packages/dsh` | DSH provider (TypeScript, compiled to committed `lib/`) |
| `packages/proxy` | Rust proxy binary + library (Cargo crate) |

## Checks before pushing

```sh
pnpm check:all   # Biome lint/format + DSH build/tests + OpenCode tests + Rust fmt/clippy/tests
```

Individual commands:

```sh
pnpm lint            # biome check .
pnpm format          # biome format --write .
pnpm build           # compile packages/dsh/src -> packages/dsh/lib
pnpm test            # DSH tests + OpenCode tests + syntax check
pnpm proxy:fmt:check
pnpm proxy:clippy
pnpm proxy:test
```

- If you change `packages/dsh/src`, run `pnpm build` and commit `packages/dsh/lib`; CI verifies it matches.
- Formatting is enforced by Biome (configured in `biome.json`) and rustfmt (`rustfmt.toml`).
- Add tests for behavior changes: `packages/dsh/test`, `packages/opencode/test`, `packages/proxy/tests`.

## Design guidelines

- Keep the harness adapters thin and reuse the same failover semantics: sticky drain, account-wide quota blocks, disable on permission/auth, cooldown on rate-limit/5xx, no replay after output.
- Provider/model/base URL/body/headers must pass through unchanged; only the credential changes.
- Never persist secrets or log API keys.
- New harness with per-request hooks → add a package adapter. A harness with only base-URL configuration → point it at the Rust proxy rather than writing a plugin.

## Releases

Tag `v*` on `main` (e.g. `git tag v0.1.0 && git push --follow-tags`). The `Release` workflow publishes both npm packages (requires `NPM_TOKEN`) and the Rust crate (requires `CARGO_REGISTRY_TOKEN`). Update `CHANGELOG.md` before tagging.
