# Security

## Reporting a vulnerability

Please report security issues privately via GitHub's [Security Advisories](https://github.com/hongkongkiwi-ai-lab/multi-commandcode-provider/security/advisories/new) rather than opening a public issue. Include the affected package, reproduction steps, and impact.

## Security model

- **No API keys in state files.** Failover state stores only account IDs/labels, quota windows, cooldowns and disabled flags. State files are written atomically with mode `0600`.
- **No keys in logs.** Error messages are redacted (`user_***`, `Bearer ***`). The OpenCode `commandcode_failover` tool and the proxy `/healthz` endpoint never expose credentials.
- **Credential sources.**
  - OpenCode: credentials stay in OpenCode's credential store; the plugin resolves them via host APIs.
  - DSH: credentials stay in `~/.dsh/.credentials.yaml` / the DSH credential service.
  - Rust proxy: accounts reference environment variables (`apiKeyEnv`); `apiKey` is accepted for convenience but not recommended. Client-supplied credentials are ignored and replaced with the selected account key.
- **Network exposure.** The Rust proxy binds `127.0.0.1:8787` by default and has **no client authentication**. Do not expose it on a public interface unless you put an authenticating reverse proxy in front of it.
- **Secrets in config.** Never commit real keys to `proxy.json`, issues, or PRs. Use environment references.
