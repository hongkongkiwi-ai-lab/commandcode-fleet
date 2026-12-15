# dsh-multi-commandcode-provider

Multi-account Command Code Go provider for DeepSeek Harness (DSH) with sticky automatic failover, forked from [`jiesou/dsh-commandcode-go-provider`](https://github.com/jiesou/dsh-commandcode-go-provider) (MIT).

See the root [README](../README.md) for behavior and configuration.

```sh
dsh plugin --profile web add file:./multi-commandcode-provider/dsh
```

Targets DSH `>=0.2.0-rc.2 <0.3`. State: `~/.cache/dsh-multi-commandcode-provider/state.json`.
