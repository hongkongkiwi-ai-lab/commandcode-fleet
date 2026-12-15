# multi-commandcode-provider

Multi-account Command Code provider plugins with **sticky automatic failover** for two harnesses:

| Package | Harness | Location |
|---|---|---|
| `opencode-multi-commandcode-provider` | [OpenCode](https://opencode.ai) (v2 plugin API) | [`opencode/`](./opencode) |
| `dsh-multi-commandcode-provider` | [DeepSeek Harness (DSH)](https://github.com/jiesou/dsh-commandcode-go-provider) 0.2.x | [`dsh/`](./dsh) |

Both plugins drain the current Command Code account until it runs out of quota or hits a permission/auth failure, then switch to the next healthy account. The provider, model, endpoint and all other settings pass through unchanged — only the account credential changes.

## Behavior

- **Sticky drain** — the active account is used until it fails; switching is not round-robin. Once a quota window resets, the provider stays on the account that took over until *it* fails, then wraps to the next healthy account.
- **Quota (5-hour / weekly / daily / monthly / billing)** — parsed from Command Code's `rateLimit.window` + `rateLimit.reset` when present, or from the error wording; the account is blocked account-wide until the reset time (default 5h when no reset is given). The in-flight request is retried on the next account.
- **Permission / auth (`403`, `401`, `PERMISSION`, `AUTH`, `MODEL_NOT_IN_PLAN`)** — the account is disabled until manually reset.
- **Rate limit / 5xx** — temporary cooldown (60s or `retry-after`).
- Safe to replay: a request that has already streamed output is never replayed on another account.

## OpenCode

### Install

Once published to npm:

```sh
opencode plugin add opencode-multi-commandcode-provider
```

Using a local checkout (OpenCode 2.5.x local plugin discovery):

```sh
git clone https://github.com/hongkongkiwi-ai-lab/multi-commandcode-provider.git
ln -sf "$PWD/multi-commandcode-provider/opencode/index.js" ~/.config/opencode/plugins/multi-commandcode-provider.js
```

Reload OpenCode (`opencode service restart` / `opencode reload`).

The plugin requires the `opencode-cmd-provider` plugin (the `commandcode` provider) and at least one saved `commandcode` API-key credential. Add accounts with `/connect` or `opencode auth login commandcode`; OpenCode stores multiple credentials for the same integration and the plugin rotates between them.

### Features

- Sticky failover between all saved `commandcode` API-key credentials, driven by OpenCode's `http.request` / `http.response` / `retry` session hooks.
- Reuses the host's provider settings (baseURL, headers, model, body) and syncs OpenCode's active credential on switch so usage panels report the account actually serving traffic.
- Caches credential listings/keys (30s / 5m) with invalidation on `credential.*`, `integration.*`, `provider.*` events so the per-request path is just a header write.
- Strips the `[CMD] ` model-name prefix (`Muse Ember 1.1` instead of `[CMD] Muse Ember 1.1`).
- State is stored at `~/.cache/opencode/commandcode-failover-state.json` and reloaded when changed by another OpenCode process; business state is only written on switches/classifications.
- Management tool `commandcode_failover`:
  - `status` — account health, current account, cooldowns/quota windows
  - `use` (credentialID/label), `enable`, `disable`, `reset`

### Configuration

Nothing required. Optional provider settings in `~/.config/opencode/opencode.json`:

```jsonc
{
  "providers": {
    "commandcode": {
      "settings": {
        // useful for faster rotation on burst 429s; opencode-cmd-provider otherwise retries the same key twice first
        "maxRetries": 0
      }
    }
  }
}
```

## DeepSeek Harness (DSH)

### Install

```sh
dsh plugin --profile web add file:./multi-commandcode-provider/dsh
```

Until the package is published to npm, point pnpm at the local directory (or a git URL with a subdirectory path if your pnpm supports it).

The plugin targets DSH `>=0.2.0-rc.2 <0.3` (tested against 0.2.1-rc.2). It is a fork of [`jiesou/dsh-commandcode-go-provider`](https://github.com/jiesou/dsh-commandcode-go-provider) 0.1.16 (MIT) extended with pooled multi-account failover.

### Configuration

Credentials live in `~/.dsh/.credentials.yaml` (or the profile's credential service):

```yaml
COMMANDCODE_API_KEY: [key 1]
COMMANDCODE_API_KEY_2: [key 2]
```

Profile patch entry (e.g. `~/.dsh/profiles/web/cordis.patch.yml`):

```yaml
- id: commandcode-go-provider
  name: dsh-multi-commandcode-provider
  config:
    accounts:
      commandcode-1:
        displayName: Command Code 1
        apiKeyEnv: COMMANDCODE_API_KEY
      commandcode-2:
        displayName: Command Code 2
        apiKeyEnv: COMMANDCODE_API_KEY_2
    failover: true            # default: one pooled route (`commandcode`) with sticky failover
    # provider: commandcode   # pooled provider route id
    # displayName: Command Code
    # failover: false         # legacy upstream behavior: one provider route per account key
    baseURL: https://api.commandcode.ai
    maxTokens: 64000
```

- With `failover: true` (default) all accounts are pooled behind one provider route (`provider`, default `commandcode`). The model picker shows that route once and requests rotate accounts automatically.
- With `failover: false` each account key becomes its own provider route, matching the upstream plugin.
- The model catalog is scanned live from `https://api.commandcode.ai/provider/v1/models?view=client` (Go-plan models, input modalities, reasoning efforts), like the upstream plugin.
- State is persisted at `~/.cache/dsh-multi-commandcode-provider/state.json`. To re-enable an account disabled by a permission error, remove its entry (or the file) and reload the profile.

## Development

```sh
# DSH package
cd dsh
npm install --include=dev
npm test        # builds TypeScript and runs test/*.test.mjs

# OpenCode package
node --check opencode/index.js
```

## Credits

- DSH provider base: [`jiesou/dsh-commandcode-go-provider`](https://github.com/jiesou/dsh-commandcode-go-provider) (MIT) — see [`dsh/LICENSE`](./dsh/LICENSE).
- OpenCode Command Code provider: [`rashidrazak/opencode-cmd-provider`](https://github.com/rashidrazak/opencode-cmd-provider).

## License

MIT — see [`LICENSE`](./LICENSE). The DSH package retains the upstream MIT notice in [`dsh/LICENSE`](./dsh/LICENSE).
