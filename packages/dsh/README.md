# dsh-multi-commandcode-provider

Multi-account Command Code Go provider for **DeepSeek Harness (DSH)** with **sticky automatic failover**.

Bidirectional fork of [`jiesou/dsh-commandcode-go-provider`](https://github.com/jiesou/dsh-commandcode-go-provider) 0.1.16 (MIT), targeting DSH `>=0.2.0-rc.2 <0.4.0` (validated on 0.2.1-rc.2; DSH 0.3 runtime shims included, not live-tested yet).

See the [root README](../../README.md) for full behavior, configuration tables and troubleshooting.

## Install

```sh
dsh plugin --profile web add file:./multi-commandcode-provider/packages/dsh
# or once published: dsh plugin --profile web add dsh-multi-commandcode-provider
```

Credentials go in `~/.dsh/.credentials.yaml`:

```yaml
COMMANDCODE_API_KEY: "user_account_1_key"
COMMANDCODE_API_KEY_2: "user_account_2_key"
```

Example profile patch (`~/.dsh/profiles/web/cordis.patch.yml`):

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
    failover: true
```

`failover: true` (default) pools all accounts behind one route (`commandcode`); set `failover: false` for upstream-style one-route-per-account.

## State

`~/.cache/multi-commandcode-provider/dsh/state.json` (override with `MULTI_COMMANDCODE_STATE_DIR`). Remove an entry or the file to re-enable a permission-disabled account.

## Development

```sh
pnpm install         # from repo root
pnpm --filter dsh-multi-commandcode-provider test
```

## License

MIT — see [`LICENSE`](./LICENSE) for the upstream notice.
