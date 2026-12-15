# opencode-multi-commandcode-provider

OpenCode plugin for multiple provider accounts with **sticky automatic failover** (default providers: `commandcode`, `deepseek`) and clean Command Code model names.

See the [root README](../../README.md) for full behavior, configuration, troubleshooting and state details.

## Install

```sh
# published package
opencode plugin add opencode-multi-commandcode-provider

# local checkout (OpenCode 2.5.x local plugin discovery)
ln -sf "$PWD/multi-commandcode-provider/packages/opencode/index.js" \
  ~/.config/opencode/plugins/multi-commandcode-provider.js
```

Then reload OpenCode (`opencode service restart`).

## Requirements

- OpenCode 2.x (tested on 2.5.1)
- `opencode-cmd-provider` (the `commandcode` provider)
- Two or more `commandcode` credentials saved in OpenCode (`/connect` or `opencode auth login commandcode`, once per account)

## What it does

- Drains the current `commandcode` account until it hits a quota window (5h/weekly/daily/monthly/billing), a permission/auth failure (`401`/`403`/`MODEL_NOT_IN_PLAN`), a rate limit or a server error; then retries on the next healthy account with the same provider/model/settings. Sticky — stays on the account that took over until it fails too.
- Syncs OpenCode's active credential on switch so usage panels report the real serving account.
- Strips the `[CMD] ` model-name prefix.
- Exposes the `commandcode_failover` tool (`status`, `use`, `enable`, `disable`, `reset`, optional `providerID`).
- Caches credential lookups with event-driven invalidation and reloads shared state across OpenCode processes.

## Providers

Default provider list: `commandcode,deepseek`. Set `options.providers` (when installed as a package with options) or `MULTI_COMMANDCODE_PROVIDERS="commandcode,deepseek,zai-coding-plan"` (local file plugin). Credentials must be stored for the provider in OpenCode and use Bearer auth.

## State

`~/.cache/multi-commandcode-provider/opencode/state.json` (override with `MULTI_COMMANDCODE_STATE_DIR`). Never contains keys.

## License

MIT
