/**
 * Sticky multi-account failover for the DSH Command Code provider.
 *
 * Accounts are drained one at a time: the active account is used until it hits
 * a quota window, rate limit, server error or permission/auth failure; then the
 * next healthy account takes over and stays current until it fails too. Quota
 * and disabled state persist in a small JSON file so a restart does not forget
 * an exhausted account.
 *
 * @module commandcode-fleet/failover
 */

import fs from 'node:fs'
import { homedir } from 'node:os'
import { dirname, join } from 'node:path'
import type { CommandCodeGoConnectionOptions } from './adapter.js'

/** One selectable account for a pooled provider route. */
export interface FailoverAccount {
  id: string
  connection: CommandCodeGoConnectionOptions
  resolveApiKey: () => Promise<string>
}

/** What a failure means for the account that produced it. */
export interface FailoverClassification {
  kind: 'disable' | 'model-block' | 'quota' | 'cooldown'
  reason: string
  until?: number
  message: string
}

/** Token usage reported by one streamed turn. */
export interface FailoverUsage {
  inputTokens?: number
  outputTokens?: number
  cacheReadTokens?: number
  reasoningTokens?: number
}

interface UsageTotals {
  requests: number
  inputTokens: number
  outputTokens: number
  cacheReadTokens: number
  reasoningTokens: number
  updatedAt: number
}

export interface FailoverPoolOptions {
  log?: (message: string) => void
  statePath?: string
}

interface QuotaState {
  until: number
  reason: string
  updatedAt: number
  message?: string
}

interface AccountState {
  disabled?: boolean
  disabledReason?: string
  disabledAt?: number
  cooldownUntil?: number
  cooldownReason?: string
  quota: Record<string, QuotaState>
  blockedModels?: Record<string, string>
  usage?: UsageTotals
  lastStatus?: number
  lastErrorType?: string
  lastErrorMessage?: string
}

interface IntegrationState {
  current?: string
  accounts: Record<string, AccountState>
}

interface PoolState {
  version: 1
  integrations: Record<string, IntegrationState>
}

const HOUR = 60 * 60 * 1000
const DAY = 24 * HOUR
const MAX_COOLDOWN = 31 * DAY

function defaultStatePath(): string {
  const cache = process.env.XDG_CACHE_HOME || join(homedir(), '.cache')
  const base = process.env.COMMANDCODE_FLEET_STATE_DIR || join(cache, 'commandcode-fleet', 'dsh')
  return join(base, 'state.json')
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function normalizeAccount(value: unknown): AccountState {
  const source = isRecord(value) ? value : {}
  const quota: Record<string, QuotaState> = {}
  if (isRecord(source.quota)) {
    for (const [scope, entry] of Object.entries(source.quota)) {
      if (!isRecord(entry) || typeof entry.until !== 'number') continue
      quota[scope] = {
        until: entry.until,
        reason: typeof entry.reason === 'string' ? entry.reason : 'unknown',
        updatedAt: typeof entry.updatedAt === 'number' ? entry.updatedAt : Date.now(),
        ...(typeof entry.message === 'string' ? { message: entry.message } : {}),
      }
    }
  }
  const blockedModels: Record<string, string> = {}
  if (isRecord(source.blockedModels)) {
    for (const [modelID, reason] of Object.entries(source.blockedModels)) {
      if (typeof reason === 'string') blockedModels[modelID] = reason
    }
  }
  const usage: UsageTotals | undefined = isRecord(source.usage)
    ? {
        requests: typeof source.usage.requests === 'number' ? source.usage.requests : 0,
        inputTokens: typeof source.usage.inputTokens === 'number' ? source.usage.inputTokens : 0,
        outputTokens: typeof source.usage.outputTokens === 'number' ? source.usage.outputTokens : 0,
        cacheReadTokens: typeof source.usage.cacheReadTokens === 'number' ? source.usage.cacheReadTokens : 0,
        reasoningTokens: typeof source.usage.reasoningTokens === 'number' ? source.usage.reasoningTokens : 0,
        updatedAt: typeof source.usage.updatedAt === 'number' ? source.usage.updatedAt : Date.now(),
      }
    : undefined
  return {
    disabled: source.disabled === true,
    ...(typeof source.disabledReason === 'string' ? { disabledReason: source.disabledReason } : {}),
    ...(typeof source.disabledAt === 'number' ? { disabledAt: source.disabledAt } : {}),
    ...(typeof source.cooldownUntil === 'number' ? { cooldownUntil: source.cooldownUntil } : {}),
    ...(typeof source.cooldownReason === 'string' ? { cooldownReason: source.cooldownReason } : {}),
    quota,
    ...(Object.keys(blockedModels).length > 0 ? { blockedModels } : {}),
    ...(usage !== undefined ? { usage } : {}),
    ...(typeof source.lastStatus === 'number' ? { lastStatus: source.lastStatus } : {}),
    ...(typeof source.lastErrorType === 'string' ? { lastErrorType: source.lastErrorType } : {}),
    ...(typeof source.lastErrorMessage === 'string' ? { lastErrorMessage: source.lastErrorMessage } : {}),
  }
}

function normalizeState(raw: unknown): PoolState {
  const state: PoolState = { version: 1, integrations: {} }
  if (!isRecord(raw) || !isRecord(raw.integrations)) return state
  for (const [integrationID, integrationValue] of Object.entries(raw.integrations)) {
    if (!isRecord(integrationValue)) continue
    const accounts: Record<string, AccountState> = {}
    if (isRecord(integrationValue.accounts)) {
      for (const [credentialID, accountValue] of Object.entries(integrationValue.accounts)) {
        accounts[credentialID] = normalizeAccount(accountValue)
      }
    }
    state.integrations[integrationID] = {
      ...(typeof integrationValue.current === 'string' ? { current: integrationValue.current } : {}),
      accounts,
    }
  }
  return state
}

function redactMessage(value: string): string {
  return String(value)
    .replace(/user_[A-Za-z0-9]+/g, 'user_***')
    .replace(/Bearer\s+[A-Za-z0-9._-]+/gi, 'Bearer ***')
    .slice(0, 500)
}

function errorFacts(error: unknown): {
  code: string
  status?: number
  message: string
  responseBody: string
  retryAfterMs?: number
} {
  const record = isRecord(error) ? error : {}
  const failure = isRecord(record.failure) ? record.failure : {}
  const code = typeof record.code === 'string' ? record.code : typeof failure.code === 'string' ? failure.code : ''
  const status =
    typeof failure.status === 'number' ? failure.status : typeof record.status === 'number' ? record.status : undefined
  const message = typeof record.message === 'string' ? record.message : String(error ?? '')
  const bodyValue = record.providerResponseBody
  const responseBody =
    typeof bodyValue === 'string'
      ? bodyValue
      : bodyValue !== undefined
        ? (() => {
            try {
              return JSON.stringify(bodyValue)
            } catch {
              return ''
            }
          })()
        : ''
  const retryAfterValue = failure.providerRetryAfterMs ?? record.providerRetryAfterMs
  const retryAfterMs =
    typeof retryAfterValue === 'number' && Number.isFinite(retryAfterValue) && retryAfterValue >= 0
      ? retryAfterValue
      : undefined
  return {
    code,
    ...(status === undefined ? {} : { status }),
    message,
    responseBody,
    ...(retryAfterMs === undefined ? {} : { retryAfterMs }),
  }
}

function walkFind(value: unknown, key: string, depth: number): Record<string, unknown> | undefined {
  if (!isRecord(value) || depth > 6) return undefined
  if (isRecord(value[key])) return value[key] as Record<string, unknown>
  for (const entry of Object.values(value)) {
    const found = walkFind(entry, key, depth + 1)
    if (found) return found
  }
  return undefined
}

function findRateLimit(text: string): Record<string, unknown> | undefined {
  const start = text.indexOf('{')
  if (start < 0) return undefined
  const candidates = [text.slice(start)]
  for (const candidate of candidates) {
    const end = candidate.lastIndexOf('}')
    const source = end >= 0 ? candidate.slice(0, end + 1) : candidate
    try {
      const parsed: unknown = JSON.parse(source)
      const rateLimit = walkFind(parsed, 'rateLimit', 0)
      if (rateLimit) return rateLimit
    } catch {
      // Not a JSON payload.
    }
  }
  return undefined
}

function boundFuture(ms: number, now: number): number | undefined {
  if (!Number.isFinite(ms)) return undefined
  const delta = ms - now
  if (delta <= 0) return undefined
  return delta > MAX_COOLDOWN ? now + MAX_COOLDOWN : ms
}

function parseResetAt(text: string, rateLimit: Record<string, unknown> | undefined, now: number): number | undefined {
  if (typeof rateLimit?.reset === 'number' && Number.isFinite(rateLimit.reset)) {
    const ms = rateLimit.reset > 1e12 ? rateLimit.reset : rateLimit.reset * 1000
    const bounded = boundFuture(ms, now)
    if (bounded !== undefined) return bounded
  }
  const iso = text.match(/\b(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?)\b/)
  if (iso) {
    const bounded = boundFuture(Date.parse(iso[1]), now)
    if (bounded !== undefined) return bounded
  }
  const epoch = text.match(/(?:resets?[_-]?(?:at|in)|resetAt|reset_at)["']?\s*[:=]\s*["']?(\d{10,13})/i)
  if (epoch) {
    const raw = Number(epoch[1])
    const bounded = boundFuture(raw > 1e12 ? raw : raw * 1000, now)
    if (bounded !== undefined) return bounded
  }
  const relative = text.match(/resets?\s+in\s+(\d+)\s*(d|day|days|h|hour|hours|m|min|minute|minutes)\b/i)
  if (relative) {
    const amount = Number(relative[1])
    const unit = relative[2].toLowerCase()
    const factor = unit.startsWith('d') ? DAY : unit.startsWith('h') ? HOUR : 60 * 1000
    const bounded = boundFuture(now + amount * factor, now)
    if (bounded !== undefined) return bounded
  }
  return undefined
}

function detectWindow(text: string, rateLimit: Record<string, unknown> | undefined): string {
  const explicit = typeof rateLimit?.window === 'string' ? rateLimit.window.toLowerCase() : ''
  if (explicit === 'fivehour' || explicit === 'five_hour' || explicit === '5h') return 'five_hour'
  if (explicit === 'weekly' || explicit === 'week') return 'weekly'
  if (explicit === 'daily' || explicit === 'day') return 'daily'
  if (/usage limit for your plan/i.test(text)) return /weekly/i.test(text) ? 'weekly' : 'five_hour'
  if (/weekly|7[- ]?day|seven[- ]?day/i.test(text)) return 'weekly'
  if (/five[- ]?hour|rolling\s*5|\b5[- ]?h(?:our)?s?\b/i.test(text)) return 'five_hour'
  if (/daily|24[- ]?hour|\b24\s*h(?:our)?s?\b/i.test(text)) return 'daily'
  if (/monthly|30[- ]?day|billing period/i.test(text)) return 'monthly'
  if (
    /premium_credits_exhausted|usage_exceeded|insufficient\s+(?:credits?|quota|balance)|spend\s*cap|credit limit|extra usage|top up/i.test(
      text,
    )
  ) {
    return 'billing'
  }
  return 'unknown'
}

function durationFor(window: string): number {
  switch (window) {
    case 'five_hour':
      return 5 * HOUR
    case 'weekly':
      return 7 * DAY
    case 'daily':
      return DAY
    case 'monthly':
    case 'billing':
      return 30 * DAY
    default:
      return 5 * HOUR
  }
}

/**
 * Classify an adapter error as an account-level failover. Returns undefined for
 * failures that are not account-specific (bad request, context overflow, abort,
 * image offload), which the adapter surfaces unchanged.
 */
export function classifyFailoverError(error: unknown, now = Date.now()): FailoverClassification | undefined {
  const facts = errorFacts(error)
  const status = facts.status
  const code = facts.code
  const text = `${facts.message}\n${facts.responseBody}`
  const message = redactMessage(facts.message || text)

  const rateLimit = findRateLimit(text)
  const window = detectWindow(text, rateLimit)
  const looksLikeQuota =
    /usage limit|quota|limit exhausted|premium_credits_exhausted|usage_exceeded|insufficient\s+(?:credits?|quota|balance)|spend\s*cap|credit limit|usage_not_included/i.test(
      text,
    )
  const isQuota =
    code === 'QUOTA' ||
    code === 'ACCOUNT_QUOTA' ||
    status === 402 ||
    looksLikeQuota ||
    (status === 429 && rateLimit !== undefined && typeof rateLimit.window === 'string')

  if (isQuota) {
    const resetAt = parseResetAt(text, rateLimit, now)
    const until = resetAt ?? now + durationFor(window)
    return { kind: 'quota', reason: window, until, message }
  }

  if (/model_not_in_plan|model not in plan/i.test(text)) {
    return { kind: 'model-block', reason: 'model-not-in-plan', message }
  }

  if (code === 'PERMISSION' || code === 'AUTH' || code === 'INVALID_CREDENTIAL' || status === 401 || status === 403) {
    return {
      kind: 'disable',
      reason: code === 'PERMISSION' ? 'permission' : code === 'INVALID_CREDENTIAL' ? 'credential' : 'auth',
      message,
    }
  }

  if (code === 'RATE_LIMIT' || status === 429) {
    const resetAt = parseResetAt(text, rateLimit, now)
    const retryAfter =
      facts.retryAfterMs === undefined
        ? undefined
        : Math.min(MAX_COOLDOWN, Math.max(1000, Math.round(facts.retryAfterMs)))
    return { kind: 'cooldown', reason: 'rate-limit', until: resetAt ?? now + (retryAfter ?? 60_000), message }
  }

  if (code === 'SERVER' || (status !== undefined && status >= 500)) {
    return { kind: 'cooldown', reason: 'server-error', until: now + 60_000, message }
  }

  if (code === 'MISSING_CREDENTIAL') {
    return { kind: 'cooldown', reason: 'missing-credential', until: now + 60_000, message }
  }

  return undefined
}

export class FailoverPool {
  private state: PoolState
  private readonly statePath: string
  private readonly log: (message: string) => void

  constructor(options: FailoverPoolOptions = {}) {
    this.statePath = options.statePath ?? defaultStatePath()
    this.log = options.log ?? (() => {})
    this.state = this.load()
  }

  private load(): PoolState {
    try {
      return normalizeState(JSON.parse(fs.readFileSync(this.statePath, 'utf8')))
    } catch {
      return normalizeState(undefined)
    }
  }

  private persist(): void {
    try {
      fs.mkdirSync(dirname(this.statePath), { recursive: true })
      const tmp = `${this.statePath}.${process.pid}.tmp`
      fs.writeFileSync(tmp, JSON.stringify(this.state, null, 2), { mode: 0o600 })
      fs.renameSync(tmp, this.statePath)
    } catch (error) {
      this.log(`state persist failed: ${error instanceof Error ? error.message : String(error)}`)
    }
  }

  private ensureIntegration(integrationID: string): IntegrationState {
    this.state.integrations[integrationID] ??= { accounts: {} }
    this.state.integrations[integrationID].accounts ??= {}
    return this.state.integrations[integrationID]
  }

  private ensureAccount(integrationID: string, credentialID: string): AccountState {
    const integration = this.ensureIntegration(integrationID)
    integration.accounts[credentialID] ??= { quota: {}, blockedModels: {} }
    const account = integration.accounts[credentialID]
    account.quota ??= {}
    account.blockedModels ??= {}
    return account
  }

  private health(
    integrationID: string,
    credentialID: string,
    modelID: string,
    now = Date.now(),
  ): { healthy: boolean; reason?: string } {
    const account = this.ensureAccount(integrationID, credentialID)
    if (account.disabled) return { healthy: false, reason: 'disabled' }
    if (account.cooldownUntil !== undefined && account.cooldownUntil > now) {
      return { healthy: false, reason: account.cooldownReason ?? 'cooldown' }
    }
    if (modelID.length > 0 && account.blockedModels?.[modelID]) {
      return { healthy: false, reason: account.blockedModels[modelID] }
    }
    for (const scope of ['*', modelID]) {
      const quota = account.quota[scope]
      if (quota !== undefined && quota.until > now) return { healthy: false, reason: quota.reason }
    }
    return { healthy: true }
  }

  /** Healthy accounts in sticky-drain order (current first, then wrap). */
  order(provider: string, modelID: string, accounts: readonly FailoverAccount[]): readonly FailoverAccount[] {
    const first = accounts[0]
    if (first === undefined) return accounts
    const integration = this.ensureIntegration(provider)
    const byID = new Map(accounts.map((account) => [account.id, account]))
    const sticky = integration.current !== undefined && byID.has(integration.current) ? integration.current : first.id
    const startIndex = accounts.findIndex((account) => account.id === sticky)
    const ordered = startIndex >= 0 ? [...accounts.slice(startIndex), ...accounts.slice(0, startIndex)] : [...accounts]
    const healthy = ordered.filter((account) => this.health(provider, account.id, modelID).healthy)
    const chosen = healthy[0] ?? ordered[0]
    if (chosen !== undefined && integration.current !== chosen.id) {
      integration.current = chosen.id
      this.persist()
    }
    return healthy.length > 0 ? healthy : ordered
  }

  /** Record a classified failure; returns undefined when the error is not account-failover. */
  recordFailure(
    provider: string,
    modelID: string,
    accountID: string,
    error: unknown,
  ): FailoverClassification | undefined {
    const classification = classifyFailoverError(error)
    if (classification === undefined) return undefined
    const account = this.ensureAccount(provider, accountID)
    const facts = errorFacts(error)
    if (facts.status === undefined) delete account.lastStatus
    else account.lastStatus = facts.status
    account.lastErrorType = facts.code || 'UNKNOWN'
    account.lastErrorMessage = classification.message
    if (classification.kind === 'disable') {
      account.disabled = true
      account.disabledReason = classification.reason
      account.disabledAt = Date.now()
      delete account.cooldownUntil
      delete account.cooldownReason
      this.log(`disabled account ${accountID}: ${classification.reason}`)
    } else if (classification.kind === 'model-block') {
      account.blockedModels ??= {}
      account.blockedModels[modelID.length > 0 ? modelID : '*'] = classification.reason
      this.log(`blocked model ${modelID || '*'} on account ${accountID}: ${classification.reason}`)
    } else if (classification.kind === 'quota') {
      account.quota['*'] = {
        until: classification.until ?? Date.now() + durationFor(classification.reason),
        reason: classification.reason,
        updatedAt: Date.now(),
        message: classification.message,
      }
      this.log(
        `quota exhausted on ${accountID} (${classification.reason}) until ${new Date(classification.until ?? Date.now()).toISOString()}`,
      )
    } else {
      account.cooldownUntil = classification.until ?? Date.now() + 60_000
      account.cooldownReason = classification.reason
      this.log(`cooling down ${accountID} (${classification.reason})`)
    }
    this.persist()
    return classification
  }

  recordSuccess(provider: string, accountID: string): void {
    const integration = this.ensureIntegration(provider)
    if (integration.current === accountID) return
    integration.current = accountID
    this.persist()
  }

  recordUsage(provider: string, accountID: string, usage: FailoverUsage): void {
    const account = this.ensureAccount(provider, accountID)
    const current = account.usage ?? {
      requests: 0,
      inputTokens: 0,
      outputTokens: 0,
      cacheReadTokens: 0,
      reasoningTokens: 0,
      updatedAt: Date.now(),
    }
    current.requests += 1
    current.inputTokens += usage.inputTokens ?? 0
    current.outputTokens += usage.outputTokens ?? 0
    current.cacheReadTokens += usage.cacheReadTokens ?? 0
    current.reasoningTokens += usage.reasoningTokens ?? 0
    current.updatedAt = Date.now()
    account.usage = current
    this.persist()
  }
}
