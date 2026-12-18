# commandcode-fleet-opencode

OpenCode plugin for multiple provider accounts with **sticky automatic failover** (default providers: `commandcode`, `deepseek`) and clean Command Code model names.

See the [root README](../../README.md) for full behavior, configuration, troubleshooting and state details.

## Install

```sh
# published package
opencode plugin add commandcode-fleet-opencode

# local checkout (OpenCode 2.5.x local plugin discovery)
ln -sf "$PWD/commandcode-fleet/packages/opencode/index.js" \
  ~/.config/opencode/plugins/commandcode-fleet.js
```

Then reload OpenCode (`opencode service restart`).

## Requirements

- OpenCode 2.x (tested on 2.5.1)
- `opencode-cmd-provider` (the `commandcode` provider)
- Two or more `commandcode` credentials saved in OpenCode (`/connect` or `opencode auth login commandcode`, once per account)

## What it does

- Drains the current `commandcode` account until it hits a quota window (5h/weekly/daily/monthly/billing), a permission/auth failure (`401`/`403`), a model plan gate (`MODEL_NOT_IN_PLAN`, scoped to that model only), a rate limit or a server error; then retries on the next healthy account with the same provider/model/settings. Sticky — stays on the account that took over until it fails too.
- Syncs OpenCode's active credential on switch so usage panels report the real serving account.
- Strips the `[CMD] ` model-name prefix.
- Exposes the `commandcode_failover` tool (`status`, `use`, `enable`, `disable`, `reset`, `usage`, `health`, `dashboard`, optional `providerID`). Fleet `usage`/`health` call the local proxy's `/usage`/`/healthz`; `dashboard` returns its URL.
- Caches credential lookups with event-driven invalidation and reloads shared state across OpenCode processes.

## Native provider mode (no plugin needed for failover)

Run `commandcode-fleet setup opencode --write` to merge a first-party `provider.commandcode-fleet` entry (OpenAI-compatible, pointed at `http://127.0.0.1:8787/v1`, with the fetched model catalog and a backup of `opencode.json`) into OpenCode config. Verified with OpenCode 2.5.1 (`opencode --standalone models` lists `commandcode-fleet/*`). The proxy then owns failover and usage; the optional plugin still adds the management tool.

## Providers

Proxy mode: set `options.proxyUrl = "http://127.0.0.1:8788"` (or `COMMANDCODE_FLEET_PROXY_URL`) plus optional `proxyToken` / `COMMANDCODE_FLEET_CLIENT_TOKEN`; set `options.protocolUrl` / `COMMANDCODE_FLEET_PROTOCOL_URL` to point fleet tool calls at a custom protocol port. Embedded mode records token usage from response bodies when available and shows it in `commandcode_failover status`.

Default provider list: `commandcode,deepseek`. Set `options.providers` (when installed as a package with options) or `COMMANDCODE_FLEET_PROVIDERS="commandcode,deepseek,zai-coding-plan"` (local file plugin). Credentials must be stored for the provider in OpenCode and use Bearer auth.

## State

`~/.cache/commandcode-fleet/opencode/state.json` (override with `COMMANDCODE_FLEET_STATE_DIR`). Never contains keys.

## License

MIT
