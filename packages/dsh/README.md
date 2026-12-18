# commandcode-fleet-dsh

Multi-account Command Code Go provider for **DeepSeek Harness (DSH)** with **sticky automatic failover**.

Bidirectional fork of [`jiesou/dsh-commandcode-go-provider`](https://github.com/jiesou/dsh-commandcode-go-provider) 0.1.16 (MIT), targeting DSH `>=0.2.0-rc.2 <0.4.0` (validated on 0.2.1-rc.2; DSH 0.3 runtime shims included, not live-tested yet).

See the [root README](../../README.md) for full behavior, configuration tables and troubleshooting.

## Install

```sh
dsh plugin --profile web add file:./commandcode-fleet/packages/dsh
# or once published: dsh plugin --profile web add commandcode-fleet-dsh
```

Credentials go in `~/.dsh/.credentials.yaml`:

```yaml
COMMANDCODE_API_KEY: "user_account_1_key"
COMMANDCODE_API_KEY_2: "user_account_2_key"
```

Example profile patch (`~/.dsh/profiles/web/cordis.patch.yml`):

```yaml
- id: commandcode-go-provider
  name: commandcode-fleet-dsh
  config:
    accounts:
      main:
        displayName: Command Code 1
        apiKeyEnv: COMMANDCODE_API_KEY
      backup:
        displayName: Command Code 2
        apiKeyEnv: COMMANDCODE_API_KEY_2
    failover: true
```

`failover: true` (default) pools all accounts behind one route (`commandcode`); set `failover: false` for upstream-style one-route-per-account. Optional `proxyUrl: http://127.0.0.1:8788` delegates `/alpha/generate` and catalog scans to the Rust proxy with a placeholder key and disables local failover. `MODEL_NOT_IN_PLAN` blocks only that model on the account instead of disabling the account for all models.

## State

`~/.cache/commandcode-fleet/dsh/state.json` (override with `COMMANDCODE_FLEET_STATE_DIR`). Also stores per-account usage totals reported by streamed turns. Remove an entry or the file to re-enable a permission-disabled account.

## Development

```sh
pnpm install         # from repo root
pnpm --filter commandcode-fleet-dsh test
```

## License

MIT — see [`LICENSE`](./LICENSE) for the upstream notice.
