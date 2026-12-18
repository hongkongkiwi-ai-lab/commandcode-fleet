# commandcode-fleet-cli

Thin `npx` launcher for the [commandcode-fleet](https://github.com/hongkongkiwi-ai-lab/commandcode-fleet) Rust binary.

```sh
npx commandcode-fleet-cli --help
npx commandcode-fleet-cli warp -- claude
```

The launcher downloads the matching GitHub release asset for Linux x86_64, macOS arm64/x86_64 or Windows x86_64 into `~/.cache/commandcode-fleet/bin/<version>/` (override cache root with `COMMANDCODE_FLEET_HOME`, or skip download with `COMMANDCODE_FLEET_BINARY=/path/to/commandcode-fleet`).

See the [root README](../../README.md) and [`packages/proxy/README.md`](../proxy/README.md) for full usage, configuration and client setup.
