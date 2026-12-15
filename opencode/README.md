# opencode-multi-commandcode-provider

OpenCode plugin for multiple Command Code accounts with sticky automatic failover and clean model names.

See the root [README](../README.md) for behavior, configuration, and state/tool details.

```sh
opencode plugin add opencode-multi-commandcode-provider
# or locally (OpenCode 2.5.x local plugin discovery):
ln -sf "$PWD/multi-commandcode-provider/opencode/index.js" ~/.config/opencode/plugins/multi-commandcode-provider.js
```

Requires the `commandcode` provider (e.g. `opencode-cmd-provider`) and two or more saved `commandcode` API-key credentials.

Tool: `commandcode_failover` — `status`, `use`, `enable`, `disable`, `reset`.
State: `~/.cache/opencode/commandcode-failover-state.json`.
