/**
 * dsh-commandcode-go-provider — Command Code Go provider for the dsh harness.
 *
 * A Go-plan subscription has no Provider-API access: the OpenAI-compatible
 * endpoints (`/provider/v1/chat/completions`) answer 403 `upgrade_required`,
 * so every request must go through Command Code's private CLI gateway at
 * `/alpha/generate`. This plugin:
 *
 * 1. Scans the client model catalog (`/provider/v1/models?view=client`, open
 *    endpoint — the same one the official `command-code` CLI reads) and keeps
 *    the models the Go plan includes, re-scanning on an interval. That catalog
 *    carries plan membership, input modalities and per-model effort support,
 *    so no model metadata is hard-coded.
 * 2. Registers one configurable provider route per configured account (the
 *    `accounts` dictionary; a single default account when it is absent) whose
 *    adapter streams over `/alpha/generate`, so the harness model picker,
 *    tools, and reasoning-effort controls all work against the Go catalog —
 *    once per account, sharing one scanned catalog.
 * 3. Resolves each account's bearer key per request through the credential
 *    seam (default `COMMANDCODE_API_KEY`), failing loud when it is missing.
 *
 * @module dsh-commandcode-go-provider
 */

import type { Context } from '@deepseek-ai/cordis'
// Augments Context with `fiber.entry` and the `loader/volatile-update` event.
import type {} from '@deepseek-ai/cordis-plugin-loader'
import { credentialRef } from '@deepseek-ai/dsh-credentials'
import { launchEnvironmentOf } from '@deepseek-ai/dsh-launch-environment'
import type { RetryPolicyConfig } from '@deepseek-ai/dsh-llm'
import {
  errorChain,
  LlmError,
  RetryPolicySchema,
  resolveImageAttachmentAccess,
  resolveRetryPolicy,
} from '@deepseek-ai/dsh-llm'
import { deepEqualJson } from '@deepseek-ai/dsh-util-values'
import z from '@deepseek-ai/schemastery'
import type { CommandCodeGoConnectionOptions, CommandCodeGoModel } from './adapter.js'
import {
  CommandCodeGoAdapter,
  DEFAULT_CONTEXT_WINDOW,
  DEFAULT_MAX_REQUEST_IMAGE_BYTES,
  DEFAULT_MAX_TOKENS,
} from './adapter.js'
import { FailoverPool } from './failover.js'
import { fetchGoModels } from './models.js'

export type { CommandCodeGoAdapterOptions, CommandCodeGoConnectionOptions, CommandCodeGoModel } from './adapter.js'
export {
  CommandCodeGoAdapter,
  DEFAULT_CONTEXT_WINDOW,
  DEFAULT_MAX_REQUEST_IMAGE_BYTES,
  DEFAULT_MAX_TOKENS,
} from './adapter.js'
export type { FailoverAccount, FailoverClassification } from './failover.js'
export { classifyFailoverError, FailoverPool } from './failover.js'
export type { GoModel } from './models.js'
export { fetchGoModels } from './models.js'
export type { ChunkState } from './protocol.js'
export { chunkState } from './protocol.js'

export const name = 'commandcode-go-provider'
export const inject = ['llm']

const DEFAULT_PROVIDER = 'commandcode'
const DEFAULT_DISPLAY_NAME = 'Command Code Go'
const DEFAULT_FAILOVER_DISPLAY_NAME = 'Command Code'
const DEFAULT_SETTINGS_NS = 'commandcode-go-provider'
const DEFAULT_API_KEY_ENV = 'COMMANDCODE_API_KEY'

/** Default gateway base; `/alpha/generate` is appended. */
const DEFAULT_BASE_URL = 'https://api.commandcode.ai'

/**
 * One account's overrides. Every field defaults to the top-level field of the
 * same name, so the top-level config doubles as the shared default.
 */
export interface AccountProfile {
  /** Picker/directory label; defaults to the account key. */
  displayName?: string
  /** Credential reference resolved per request; defaults to the top-level `apiKeyEnv`. */
  apiKeyEnv?: string
  /** Gateway base URL; defaults to the top-level `baseURL`. */
  baseURL?: string
  /** Default per-request output cap; defaults to the top-level `maxTokens`. */
  maxTokens?: number
  /** Positive context capacity used when the selected model has no exact value; defaults to the top-level value. */
  defaultContextWindow?: number
  /** Inline image budget for one request; defaults to the top-level value. */
  maxRequestImageBytes?: number
  /** Provider-owned model-request retry policy; defaults to the top-level `retryPolicy`. */
  retryPolicy?: RetryPolicyConfig
}

/**
 * Plugin configuration, validated by the same-named schemastery schema and
 * doubling as the `dsh-commandcode-go-provider` settings-section shape.
 */
export interface Config {
  /** Named accounts; each key becomes an independent provider route. Absent or empty = one account from the top-level fields. */
  accounts?: Record<string, AccountProfile>
  /** Credential reference resolved per request; defaults to `COMMANDCODE_API_KEY`. Also every account's default. */
  apiKeyEnv?: string
  /** Gateway base URL; defaults to `https://api.commandcode.ai`. Also every account's default. */
  baseURL?: string
  /** Default per-request output cap (default 64,000); explicit request values win. Also every account's default. */
  maxTokens?: number
  /** Positive context capacity used when the selected model has no exact value (default 1,000,000). Also every account's default. */
  defaultContextWindow?: number
  /**
   * Inline base64 image bytes one request accepts before it must be offloaded
   * (default 4 MiB). Images are re-sent on every turn because the gateway keeps
   * no server-side copy, so a request above this budget fails with
   * `IMAGE_OFFLOAD_REQUIRED`; the harness then records the oldest occurrences
   * as offloaded and retries. Also every account's default.
   */
  maxRequestImageBytes?: number
  /** Provider-owned model-request retry policy; omission uses normal defaults. Also every account's default. */
  retryPolicy?: RetryPolicyConfig
  /**
   * Send gateway traffic over HTTP/1.1 (default `false`: the runtime's own
   * protocol choice, HTTP/2 on Node >= 26). The gateway's edge resets HTTP/2
   * streams with `ENHANCE_YOUR_CALM` under concurrent traffic; HTTP/1.1 turns
   * the same limit into a readable 429.
   */
  http1?: boolean
  /**
   * Pool every account behind one provider route and drain them stickily with
   * automatic failover (default `true`). Set `false` for one provider route per
   * account (the upstream single-account-per-route behavior).
   */
  failover?: boolean
  /** Provider route id for the pooled failover provider (default `commandcode`). */
  provider?: string
  /** Display name for the pooled provider; defaults to `Command Code` (pooled) or `Command Code Go` (single/legacy). */
  displayName?: string
  /**
   * Optional proxy base URL (for example `http://127.0.0.1:8788`, the native
   * listener). When set, the provider sends `/alpha/generate` and catalog
   * traffic to that proxy with a placeholder key and disables local failover;
   * the proxy owns account rotation and usage accounting.
   */
  proxyUrl?: string
}

export const AccountProfile: z<AccountProfile> = z.object({
  displayName: z.string(),
  apiKeyEnv: z.string().role('credential-ref'),
  baseURL: z.string(),
  maxTokens: z.number().step(1).min(1).max(Number.MAX_SAFE_INTEGER),
  defaultContextWindow: z.number().step(1).min(1),
  maxRequestImageBytes: z.number().step(1).min(1).max(Number.MAX_SAFE_INTEGER),
  retryPolicy: RetryPolicySchema,
})

export const Config = z.object({
  accounts: z.dict(AccountProfile).default({}).volatile(),
  apiKeyEnv: z.string().role('credential-ref').default(DEFAULT_API_KEY_ENV).volatile(),
  baseURL: z.string().default(DEFAULT_BASE_URL).volatile(),
  maxTokens: z.number().step(1).min(1).max(Number.MAX_SAFE_INTEGER).default(DEFAULT_MAX_TOKENS).volatile(),
  defaultContextWindow: z.number().step(1).min(1).default(DEFAULT_CONTEXT_WINDOW).volatile(),
  maxRequestImageBytes: z
    .number()
    .step(1)
    .min(1)
    .max(Number.MAX_SAFE_INTEGER)
    .default(DEFAULT_MAX_REQUEST_IMAGE_BYTES)
    .volatile(),
  retryPolicy: RetryPolicySchema.volatile(),
  http1: z.boolean().default(false).volatile(),
  failover: z.boolean().default(true).volatile(),
  provider: z.string().default(DEFAULT_PROVIDER).volatile(),
  displayName: z.string().default('').volatile(),
  proxyUrl: z.string().default('').volatile(),
})

/**
 * {@link Config} as the Loader holds it: every field is volatile, so a settings write
 * reaches the running plugin as a committed reference instead of remounting it, and
 * the field is one the settings service shows a form for.
 */
type LiveConfig = Schemastery.TypeT<typeof Config>

/**
 * The committed configuration as plain mutable values, which is the {@link Config}
 * shape {@link resolveAccounts} and {@link multiAccount} consume. Unwrapping the
 * references yields immutable snapshots; cloning is what makes them workable again.
 */
function liveConfig(config: LiveConfig): Config {
  return structuredClone({
    accounts: config.accounts.get(),
    apiKeyEnv: config.apiKeyEnv.get(),
    baseURL: config.baseURL.get(),
    maxTokens: config.maxTokens.get(),
    defaultContextWindow: config.defaultContextWindow.get(),
    maxRequestImageBytes: config.maxRequestImageBytes.get(),
    retryPolicy: config.retryPolicy.get(),
    http1: config.http1.get(),
    failover: config.failover.get(),
    provider: config.provider.get(),
    displayName: config.displayName.get(),
    proxyUrl: config.proxyUrl.get(),
  }) as Config
}

function proxyUrlOf(config: Config): string | undefined {
  const value = config.proxyUrl?.trim()
  return value !== undefined && value.length > 0 ? value.replace(/\/+$/, '') : undefined
}

/** Resolved connection facts per provider route, keyed by route id. */
export type ResolvedAccounts = Map<string, CommandCodeGoConnectionOptions>

function assertUsableApiKey(raw: string, ref: string): string {
  const key = raw.trim()
  if (
    key.length === 0 ||
    Array.from(key).some((ch) => {
      const code = ch.charCodeAt(0)
      return code < 0x20 || code >= 0x7f
    })
  ) {
    throw new LlmError(
      `commandcode-go-provider: the API key resolved from ${ref} is blank or contains characters no HTTP header can carry; set ${ref} to the raw key alone`,
      'INVALID_CREDENTIAL',
    )
  }
  return key
}

/** Whether the config declares named accounts rather than the default single one. */
function multiAccount(config: Config): boolean {
  return Object.keys(config.accounts ?? {}).length > 0
}

/**
 * The one explicit resolve step from raw config to per-route connection
 * facts. An absent or empty `accounts` dictionary means one synthetic default
 * account on the top-level fields; otherwise every key is a route and the
 * top-level fields are each account's shared defaults. Bounds are the
 * schema's job, so this only maps.
 */
export function resolveAccounts(config: Config, scanned: readonly CommandCodeGoModel[]): ResolvedAccounts {
  const declared = Object.entries(config.accounts ?? {})
  const routes: readonly (readonly [string, AccountProfile | undefined])[] =
    declared.length === 0 ? [[DEFAULT_PROVIDER, undefined]] : declared
  const proxy = proxyUrlOf(config)
  return new Map(
    routes.map(([key, profile]) => [
      key,
      {
        // The synthetic single account keeps the product label; a declared
        // account falls back to its own key, like the official pi-ai adapter.
        displayName: profile?.displayName ?? (profile === undefined ? DEFAULT_DISPLAY_NAME : key),
        apiKeyEnv: credentialRef(profile?.apiKeyEnv ?? config.apiKeyEnv ?? DEFAULT_API_KEY_ENV),
        baseURL: proxy ?? profile?.baseURL ?? config.baseURL ?? DEFAULT_BASE_URL,
        maxTokens: profile?.maxTokens ?? config.maxTokens ?? DEFAULT_MAX_TOKENS,
        defaultContextWindow: profile?.defaultContextWindow ?? config.defaultContextWindow ?? DEFAULT_CONTEXT_WINDOW,
        maxRequestImageBytes:
          profile?.maxRequestImageBytes ?? config.maxRequestImageBytes ?? DEFAULT_MAX_REQUEST_IMAGE_BYTES,
        models: scanned,
        retryPolicy: resolveRetryPolicy(
          profile?.retryPolicy ?? config.retryPolicy,
          'commandcode-go-provider: retryPolicy',
        ),
        http1: config.http1 ?? false,
      },
    ]),
  )
}

/** Whether the plugin registers one pooled failover route (default) or one route per account. */
function failoverMode(config: Config): boolean {
  return config.failover !== false
}

/** Provider route id used by the pooled failover provider. */
function pooledProviderID(config: Config): string {
  const id = config.provider?.trim()
  return id !== undefined && id.length > 0 ? id : DEFAULT_PROVIDER
}

/** Connection facts for the pooled failover route, built from the top-level config defaults. */
export function resolvePoolConnection(
  config: Config,
  scanned: readonly CommandCodeGoModel[],
): CommandCodeGoConnectionOptions {
  const configured = config.displayName?.trim()
  return {
    displayName:
      configured !== undefined && configured.length > 0
        ? configured
        : multiAccount(config)
          ? DEFAULT_FAILOVER_DISPLAY_NAME
          : DEFAULT_DISPLAY_NAME,
    apiKeyEnv: credentialRef(config.apiKeyEnv ?? DEFAULT_API_KEY_ENV),
    baseURL: proxyUrlOf(config) ?? config.baseURL ?? DEFAULT_BASE_URL,
    maxTokens: config.maxTokens ?? DEFAULT_MAX_TOKENS,
    defaultContextWindow: config.defaultContextWindow ?? DEFAULT_CONTEXT_WINDOW,
    maxRequestImageBytes: config.maxRequestImageBytes ?? DEFAULT_MAX_REQUEST_IMAGE_BYTES,
    models: scanned,
    retryPolicy: resolveRetryPolicy(config.retryPolicy, 'commandcode-go-provider: retryPolicy'),
    http1: config.http1 ?? false,
  }
}

export function apply(ctx: Context, config: LiveConfig): void {
  // The live-scanned catalog lives OUTSIDE the settings-backed config so a
  // scan cannot be clobbered by a settings snapshot; every account reads the
  // merged view through this thunk.
  let scanned: CommandCodeGoModel[] = []
  // The Loader owns this namespace, so the configuration form is addressed by
  // the profile entry id that mounted this plugin.
  const settingsNs = ctx.fiber.entry?.options.id ?? DEFAULT_SETTINGS_NS
  let lastRaw: Config | undefined
  let lastScanned: readonly CommandCodeGoModel[] | undefined
  let memoized: ResolvedAccounts | undefined
  const accounts = (): ResolvedAccounts => {
    const raw = liveConfig(config)
    // The resolved snapshot must stay identical across operations that observe
    // no change, so it is memoized on the committed configuration plus the scan.
    if (memoized !== undefined && lastScanned === scanned && lastRaw !== undefined && deepEqualJson(raw, lastRaw)) {
      return memoized
    }
    const next = resolveAccounts(raw, scanned)
    lastRaw = raw
    lastScanned = scanned
    memoized = next
    return next
  }

  const resolveApiKeyForAccount = async (account: CommandCodeGoConnectionOptions, label: string): Promise<string> => {
    if (proxyUrlOf(liveConfig(config)) !== undefined) return 'proxy'
    const ref = account.apiKeyEnv
    const credentials = ctx.get('credentials')
    if (credentials !== undefined) {
      const hit = await credentials.resolve(ref)
      if (hit !== undefined) return assertUsableApiKey(hit.value, ref)
    } else {
      const ambient = launchEnvironmentOf(ctx).get(ref)
      if (ambient !== undefined && ambient.value.length > 0) {
        return assertUsableApiKey(ambient.value, ref)
      }
    }
    throw new LlmError(
      `commandcode-go-provider: no API key for "${label}"; store ${ref} through the credentials` +
        ` service (the web Models page writes it), or export ${ref} in the launching environment`,
      'MISSING_CREDENTIAL',
    )
  }

  const resolveApiKey = async (provider: string): Promise<string> => {
    if (proxyUrlOf(liveConfig(config)) !== undefined) return 'proxy'
    const account = accounts().get(provider)
    if (account === undefined) {
      throw new LlmError(`commandcode-go-provider: provider route "${provider}" has no account`, 'INVALID_ADAPTER')
    }
    return resolveApiKeyForAccount(account, provider)
  }

  const pool = new FailoverPool({
    log: (message) => ctx.logger.warn('[commandcode-fleet] %s', message),
  })

  const accountFor = (provider: string): CommandCodeGoConnectionOptions => {
    const raw = liveConfig(config)
    if (failoverMode(raw) && provider === pooledProviderID(raw)) {
      return resolvePoolConnection(raw, scanned)
    }
    const account = accounts().get(provider)
    if (account === undefined) {
      throw new LlmError(`commandcode-go-provider: provider route "${provider}" has no account`, 'INVALID_ADAPTER')
    }
    return account
  }

  const adapter = new CommandCodeGoAdapter({
    account: accountFor,
    resolveApiKey,
    failover: (provider, model) => {
      const raw = liveConfig(config)
      if (proxyUrlOf(raw) !== undefined) return undefined
      if (!failoverMode(raw) || provider !== pooledProviderID(raw)) return undefined
      const views = [...accounts().entries()].map(([id, connection]) => ({
        id,
        connection,
        resolveApiKey: () => resolveApiKeyForAccount(connection, connection.displayName || id),
      }))
      return pool.order(provider, model, views)
    },
    onFailoverFailure: (provider, model, accountID, error) =>
      pool.recordFailure(provider, model, accountID, error) !== undefined,
    onFailoverSuccess: (provider, accountID) => pool.recordSuccess(provider, accountID),
    onUsage: (provider, accountID, usage) => pool.recordUsage(provider, accountID, usage),
    // Resolved lazily at request time: the service is present in every web
    // deployment, and a context without one degrades to the adapter's clear
    // image error instead of a raw cordis trap message.
    resolveAttachments: () => {
      try {
        return ctx.get('attachments')
      } catch {
        return undefined
      }
    },
    // Bridges the stored image object into the current tool execution world, so
    // an offloaded occurrence still names a path the model can read.
    resolveImageAccess: (attachments, ref) =>
      resolveImageAttachmentAccess(attachments, (hostPath) => ctx.get('fs')?.processPathFromHostPath(hostPath), ref),
  })

  /**
   * Directory entries: one configurable provider per account. Sorted by
   * route id, so a settings write that merely reorders keys is not mistaken
   * for a change. The single account addresses the section root (the stored
   * shape it has always had); declared accounts address their own
   * `accounts.<key>` scope, like the official pi-ai adapter.
   */
  const directoryEntries = () => {
    const raw = liveConfig(config)
    if (failoverMode(raw)) {
      const provider = pooledProviderID(raw)
      const connection = resolvePoolConnection(raw, scanned)
      return [
        {
          provider,
          displayName: connection.displayName,
          settingsNs,
          settingsPath: [],
        },
      ]
    }
    const declared = multiAccount(raw)
    return [...accounts().entries()]
      .sort(([left], [right]) => left.localeCompare(right))
      .map(([provider, account]) => ({
        provider,
        displayName: account.displayName,
        settingsNs,
        settingsPath: declared ? ['accounts', provider] : [],
      }))
  }

  /**
   * Registration facts: a change here must re-register the adapter routes.
   * Sorted like the directory entries for the same reason.
   */
  const registrationFacts = () => {
    const raw = liveConfig(config)
    if (failoverMode(raw)) {
      const provider = pooledProviderID(raw)
      const connection = resolvePoolConnection(raw, scanned)
      return [{ provider, retryPolicy: connection.retryPolicy }]
    }
    return [...accounts().entries()]
      .sort(([left], [right]) => left.localeCompare(right))
      .map(([provider, account]) => ({ provider, retryPolicy: account.retryPolicy }))
  }

  let directory: ReturnType<typeof ctx.llm.registerConfigurableProviders> | undefined
  let registeredDirectory: readonly unknown[] | undefined
  const ensureDirectory = (): void => {
    const entries = directoryEntries()
    if (deepEqualJson(entries, registeredDirectory)) return
    if (directory === undefined) directory = ctx.llm.registerConfigurableProviders(entries)
    else directory.replace(entries)
    registeredDirectory = entries
  }

  let registration: ReturnType<typeof ctx.llm.registerAdapter> | undefined
  let registeredFacts: readonly unknown[] | undefined
  const ensureRegistrationFacts = (): void => {
    const facts = registrationFacts()
    if (deepEqualJson(facts, registeredFacts)) return
    const raw = liveConfig(config)
    const routes = failoverMode(raw) ? [pooledProviderID(raw)] : [...accounts().keys()].sort()
    if (registration === undefined) registration = ctx.llm.registerAdapter(routes, adapter)
    else registration.replace(routes)
    registeredFacts = facts
  }

  ensureDirectory()
  ensureRegistrationFacts()

  // Every field is volatile, so the Loader commits a settings write into this
  // fiber and announces it here instead of remounting; re-derive the routes.
  ctx.on('loader/volatile-update', () => {
    try {
      ensureRegistrationFacts()
    } catch (error: unknown) {
      ctx.logger.error(
        '[commandcode-go-provider] keeping the previously registered routes after a refused update: %s',
        errorChain(error),
      )
    }
    try {
      ensureDirectory()
    } catch (error: unknown) {
      ctx.logger.error(
        '[commandcode-go-provider] keeping the previous configurable-provider directory after a refused update: %s',
        errorChain(error),
      )
    }
  })

  /** Scan the Go catalog and swap it into the adapter's view. */
  async function sync(): Promise<void> {
    // The client catalog owns the facts the plain Provider API withholds: which
    // plan each model belongs to, which modalities it takes, and which
    // reasoning efforts it accepts. Without it there is no honest Go filter, so
    // a failed scan keeps the previous catalog instead of guessing.
    const proxy = proxyUrlOf(liveConfig(config))
    const next = proxy ? await fetchGoModels(`${proxy}/provider/v1/models?view=client`) : await fetchGoModels()
    if (next.length === 0) {
      throw new Error('no Go models found; keeping the previous catalog')
    }
    if (deepEqualJson(next, scanned)) return
    scanned = next
    ctx.logger.info(
      '[commandcode-go-provider] synced %d Go model(s): %s',
      next.length,
      next.map((m) => m.id).join(', '),
    )
  }

  void sync().catch((error: unknown) => {
    ctx.logger.warn('[commandcode-go-provider] initial scan failed: %s', errorChain(error))
  })
}
