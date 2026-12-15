# multi-commandcode-proxy

Rust local proxy that exposes **OpenAI-compatible** (`/v1/chat/completions`, `/v1/responses`, `/v1/models`) and **Anthropic-compatible** (`/v1/messages`) endpoints backed by multiple Command Code accounts, with the same sticky automatic failover as the OpenCode and DSH plugins.

See the [root README](../../README.md#rust-proxy-any-harness) for full configuration, harness setup and caveats.

## Build & run

```sh
cargo build --release
./target/release/multi-commandcode-proxy --config ~/.config/multi-commandcode-provider/proxy.json
```

Config file example (`~/.config/multi-commandcode-provider/proxy.json`):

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

Or with no config file: `COMMANDCODE_API_KEYS="key1,key2" multi-commandcode-proxy`.

## Endpoints

- `POST /v1/chat/completions`
- `POST /v1/messages`
- `POST /v1/responses`
- `GET /v1/models`
- `GET /healthz`

State: `~/.cache/multi-commandcode-provider/proxy/state.json` (override with `MULTI_COMMANDCODE_STATE_DIR`). No keys are stored.

The proxy targets Command Code's Provider API (`/provider/v1/...`). Go-plan accounts that only have `/alpha/generate` access receive the upstream `403 upgrade_required` unchanged — use the OpenCode/DSH plugins for those.

## Tests

```sh
cargo test
```
