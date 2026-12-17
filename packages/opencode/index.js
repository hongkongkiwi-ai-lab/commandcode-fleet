import fs from "node:fs"
import { homedir } from "node:os"
import { dirname, join } from "node:path"

const COMMANDCODE_PROVIDER_ID = "commandcode"
const DEFAULT_PROVIDERS = ["commandcode", "deepseek"]
let providerIds = new Set(
  (process.env.COMMANDCODE_FLEET_PROVIDERS ?? DEFAULT_PROVIDERS.join(","))
    .split(",")
    .map((value) => value.trim())
    .filter(Boolean),
)
if (providerIds.size === 0) providerIds = new Set(DEFAULT_PROVIDERS)

function normalizeProviderList(value) {
  const list = Array.isArray(value) ? value : typeof value === "string" ? value.split(",") : []
  return [...new Set(list.map((entry) => (typeof entry === "string" ? entry.trim() : "")).filter(Boolean))]
}

function configuredProviders(ctx) {
  const fromOptions = normalizeProviderList(ctx?.options?.providers)
  if (fromOptions.length > 0) return fromOptions
  const fromEnv = normalizeProviderList(process.env.COMMANDCODE_FLEET_PROVIDERS)
  if (fromEnv.length > 0) return fromEnv
  return DEFAULT_PROVIDERS
}

function configuredProxyUrl(ctx) {
  const fromOptions = typeof ctx?.options?.proxyUrl === "string" ? ctx.options.proxyUrl.trim() : ""
  const fromEnv =
    typeof process.env.COMMANDCODE_FLEET_PROXY_URL === "string" ? process.env.COMMANDCODE_FLEET_PROXY_URL.trim() : ""
  const value = fromOptions || fromEnv
  return value.length > 0 ? value.replace(/\/+$/, "") : ""
}

function configuredProxyToken(ctx) {
  const fromOptions = typeof ctx?.options?.proxyToken === "string" ? ctx.options.proxyToken.trim() : ""
  const fromEnv =
    typeof process.env.COMMANDCODE_FLEET_CLIENT_TOKEN === "string"
      ? process.env.COMMANDCODE_FLEET_CLIENT_TOKEN.trim()
      : typeof process.env.COMMANDCODE_FLEET_PROXY_TOKEN === "string"
        ? process.env.COMMANDCODE_FLEET_PROXY_TOKEN.trim()
        : ""
  return fromOptions || fromEnv
}

function rewriteRequestUrl(request, baseUrl) {
  if (!isRecord(request)) return false
  const raw = typeof request.url === "string" ? request.url : request.url?.toString?.()
  if (typeof raw !== "string" || raw.length === 0) return false
  try {
    const original = new URL(raw)
    const target = new URL(baseUrl)
    const prefix = target.pathname.replace(/\/+$/, "")
    request.url = `${target.origin}${prefix}${original.pathname}${original.search}`
    return true
  } catch {
    return false
  }
}

function applyProxyAuth(headers, token) {
  if (!isRecord(headers)) return
  headers.authorization = `Bearer ${token}`
  delete headers.Authorization
  for (const name of ["x-api-key", "api-key", "x-goog-api-key", "anthropic-api-key", "x-stainless-api-key"]) {
    delete headers[name]
  }
}

function configuredFleetProtocolUrl(ctx) {
  const fromOptions = typeof ctx?.options?.protocolUrl === "string" ? ctx.options.protocolUrl.trim() : ""
  const fromEnv =
    typeof process.env.COMMANDCODE_FLEET_PROTOCOL_URL === "string"
      ? process.env.COMMANDCODE_FLEET_PROTOCOL_URL.trim()
      : ""
  const explicit = fromOptions || fromEnv
  if (explicit) return explicit.replace(/\/+$/, "")
  const native = configuredProxyUrl(ctx)
  if (native) {
    try {
      const url = new URL(native)
      if (url.port === "8788" || url.port === "") url.port = "8787"
      return `${url.protocol}//${url.host}`
    } catch {}
  }
  return "http://127.0.0.1:8787"
}

let proxyUrl = ""
let proxyToken = ""
let fleetProtocolUrl = "http://127.0.0.1:8787"

function extractUsageFromResponse(response) {
  const candidates = []
  const body = response?.body
  if (isRecord(body)) candidates.push(body)
  if (typeof body === "string") {
    try {
      candidates.push(JSON.parse(body))
    } catch {
      for (const line of body.split(/\r?\n/)) {
        const trimmed = line.trim()
        const payload = trimmed.startsWith("data:") ? trimmed.slice(5).trim() : trimmed
        if (!payload || payload === "[DONE]") continue
        try {
          candidates.push(JSON.parse(payload))
        } catch {}
      }
    }
  }
  if (candidates.length === 0) return undefined
  const totals = { inputTokens: 0, outputTokens: 0, cacheReadTokens: 0, reasoningTokens: 0 }
  let seen = false
  const asNumber = (value) => (typeof value === "number" && Number.isFinite(value) && value >= 0 ? value : undefined)
  const field = (object, keys) => {
    for (const key of keys) {
      const value = asNumber(object[key])
      if (value !== undefined) return value
    }
    return undefined
  }
  const visit = (value, depth) => {
    if (depth > 6 || !isRecord(value)) return
    const input = field(value, ["input_tokens", "prompt_tokens", "inputTokens", "promptTokenCount"])
    const output = field(value, ["output_tokens", "completion_tokens", "outputTokens", "candidatesTokenCount"])
    const cache =
      field(value, ["cache_read_input_tokens", "cache_read_tokens", "cached_tokens", "cachedContentTokenCount"]) ??
      (isRecord(value.inputTokenDetails) ? field(value.inputTokenDetails, ["cacheReadTokens"]) : undefined)
    const reasoning =
      field(value, ["reasoning_tokens", "reasoningTokens", "thoughtsTokenCount"]) ??
      (isRecord(value.outputTokenDetails) ? field(value.outputTokenDetails, ["reasoningTokens"]) : undefined)
    if (input !== undefined || output !== undefined || cache !== undefined || reasoning !== undefined) {
      seen = true
      if (input !== undefined) totals.inputTokens = Math.max(totals.inputTokens, input)
      if (output !== undefined) totals.outputTokens = Math.max(totals.outputTokens, output)
      if (cache !== undefined) totals.cacheReadTokens = Math.max(totals.cacheReadTokens, cache)
      if (reasoning !== undefined) totals.reasoningTokens = Math.max(totals.reasoningTokens, reasoning)
    }
    for (const entry of Object.values(value)) visit(entry, depth + 1)
  }
  for (const candidate of candidates) visit(candidate, 0)
  return seen ? totals : undefined
}

async function fleetRequestJson(path, method = "GET") {
  const headers = {}
  if (proxyToken) headers["x-proxy-token"] = proxyToken
  const response = await fetch(`${fleetProtocolUrl}${path}`, { method, headers })
  const text = await response.text()
  if (!response.ok) throw new Error(`HTTP ${response.status}: ${text.slice(0, 300)}`)
  try {
    return JSON.parse(text)
  } catch {
    return text
  }
}
const CACHE_ROOT = process.env.XDG_CACHE_HOME || join(homedir(), ".cache")
const STATE_BASE = process.env.COMMANDCODE_FLEET_STATE_DIR || join(CACHE_ROOT, "commandcode-fleet", "opencode")
const STATE_FILE = join(STATE_BASE, "state.json")
const LEGACY_STATE_FILE = join(CACHE_ROOT, "opencode", "commandcode-failover-state.json")
const HOUR = 60 * 60 * 1000
const DAY = 24 * HOUR
const MAX_COOLDOWN = 31 * DAY
const FAILOVER_STATUS = new Set([401, 402, 403, 429, 500, 502, 503, 504, 529])

function log(message) {
  try {
    console.warn(`[commandcode-fleet] ${message}`)
  } catch {}
}

function isRecord(value) {
  return Boolean(value) && typeof value === "object" && !Array.isArray(value)
}

function normalizeState(raw) {
  const state = { version: 1, integrations: {} }
  if (!isRecord(raw) || !isRecord(raw.integrations)) return state
  for (const [integrationID, integrationValue] of Object.entries(raw.integrations)) {
    if (!isRecord(integrationValue)) continue
    const integration = { accounts: {} }
    if (typeof integrationValue.current === "string") integration.current = integrationValue.current
    if (isRecord(integrationValue.accounts)) {
      for (const [credentialID, accountValue] of Object.entries(integrationValue.accounts)) {
        if (!isRecord(accountValue)) continue
        const account = { disabled: accountValue.disabled === true, quota: {}, blockedModels: {} }
        if (typeof accountValue.disabledReason === "string") account.disabledReason = accountValue.disabledReason
        if (typeof accountValue.disabledAt === "number") account.disabledAt = accountValue.disabledAt
        if (typeof accountValue.cooldownUntil === "number") account.cooldownUntil = accountValue.cooldownUntil
        if (typeof accountValue.cooldownReason === "string") account.cooldownReason = accountValue.cooldownReason
        if (typeof accountValue.lastStatus === "number") account.lastStatus = accountValue.lastStatus
        if (typeof accountValue.lastErrorType === "string") account.lastErrorType = accountValue.lastErrorType
        if (typeof accountValue.lastErrorMessage === "string") account.lastErrorMessage = accountValue.lastErrorMessage
        if (isRecord(accountValue.blockedModels)) {
          for (const [modelID, reason] of Object.entries(accountValue.blockedModels)) {
            if (typeof reason === "string") account.blockedModels[modelID] = reason
          }
        }
        if (isRecord(accountValue.usage)) {
          const usage = accountValue.usage
          account.usage = {
            requests: typeof usage.requests === "number" ? usage.requests : 0,
            inputTokens: typeof usage.inputTokens === "number" ? usage.inputTokens : 0,
            outputTokens: typeof usage.outputTokens === "number" ? usage.outputTokens : 0,
            cacheReadTokens: typeof usage.cacheReadTokens === "number" ? usage.cacheReadTokens : 0,
            reasoningTokens: typeof usage.reasoningTokens === "number" ? usage.reasoningTokens : 0,
            updatedAt: typeof usage.updatedAt === "number" ? usage.updatedAt : Date.now(),
          }
        }
        if (isRecord(accountValue.quota)) {
          for (const [scope, quotaValue] of Object.entries(accountValue.quota)) {
            if (!isRecord(quotaValue) || typeof quotaValue.until !== "number") continue
            account.quota[scope] = {
              until: quotaValue.until,
              reason: typeof quotaValue.reason === "string" ? quotaValue.reason : "unknown",
              updatedAt: typeof quotaValue.updatedAt === "number" ? quotaValue.updatedAt : Date.now(),
              ...(typeof quotaValue.message === "string" ? { message: quotaValue.message } : {}),
            }
          }
        }
        integration.accounts[credentialID] = account
      }
    }
    state.integrations[integrationID] = integration
  }
  return state
}

let stateCache
let stateMtimeMs = 0
let stateMtimeCheckedAt = 0
const STATE_RELOAD_INTERVAL_MS = 2000

function readStateFrom(file) {
  try {
    const info = fs.statSync(file)
    return { mtimeMs: info.mtimeMs, state: normalizeState(JSON.parse(fs.readFileSync(file, "utf8"))) }
  } catch {
    return undefined
  }
}

function readStateFile() {
  const primary = readStateFrom(STATE_FILE)
  if (primary) {
    stateMtimeMs = primary.mtimeMs
    return primary.state
  }
  const legacy = readStateFrom(LEGACY_STATE_FILE)
  if (legacy) {
    stateMtimeMs = legacy.mtimeMs
    return legacy.state
  }
  return undefined
}

function getState() {
  const now = Date.now()
  if (now - stateMtimeCheckedAt >= STATE_RELOAD_INTERVAL_MS) {
    stateMtimeCheckedAt = now
    try {
      const info = fs.statSync(STATE_FILE)
      if (info.mtimeMs !== stateMtimeMs) {
        stateMtimeMs = info.mtimeMs
        stateCache = normalizeState(JSON.parse(fs.readFileSync(STATE_FILE, "utf8")))
      }
    } catch {
      // Missing state file: keep the in-memory state until the next persist.
    }
  }
  if (stateCache) return stateCache
  stateCache = readStateFile() ?? normalizeState(undefined)
  return stateCache
}

function persist() {
  try {
    fs.mkdirSync(dirname(STATE_FILE), { recursive: true })
    const tmp = `${STATE_FILE}.${process.pid}.tmp`
    fs.writeFileSync(tmp, JSON.stringify(stateCache ?? getState(), null, 2), { mode: 0o600 })
    fs.renameSync(tmp, STATE_FILE)
    try {
      stateMtimeMs = fs.statSync(STATE_FILE).mtimeMs
      stateMtimeCheckedAt = Date.now()
    } catch {}
  } catch (error) {
    log(`persist failed: ${error instanceof Error ? error.message : String(error)}`)
  }
}

function ensureIntegration(state, integrationID) {
  state.integrations[integrationID] ??= { accounts: {} }
  state.integrations[integrationID].accounts ??= {}
  return state.integrations[integrationID]
}

function ensureAccount(state, integrationID, credentialID) {
  const integration = ensureIntegration(state, integrationID)
  integration.accounts[credentialID] ??= { disabled: false, quota: {}, blockedModels: {} }
  const account = integration.accounts[credentialID]
  account.quota ??= {}
  return account
}

function accountHealth(state, integrationID, credentialID, modelID, now = Date.now()) {
  const account = ensureAccount(state, integrationID, credentialID)
  if (account.disabled) return { healthy: false, reason: "disabled" }
  if (account.cooldownUntil && account.cooldownUntil > now) {
    return { healthy: false, reason: account.cooldownReason || "cooldown" }
  }
  if (modelID && account.blockedModels?.[modelID]) {
    return { healthy: false, reason: account.blockedModels[modelID] }
  }
  for (const scope of ["*", modelID]) {
    const quota = account.quota[scope]
    if (quota && quota.until > now) return { healthy: false, reason: quota.reason || "quota" }
  }
  return { healthy: true }
}

const ACCOUNTS_TTL_MS = 30_000
const KEY_TTL_MS = 5 * 60_000

const integrationCache = new Map()
const accountsCache = new Map()
const keyCache = new Map()

function invalidateCaches() {
  integrationCache.clear()
  accountsCache.clear()
  keyCache.clear()
}

function markActiveCached(integrationID, credentialID) {
  const cached = accountsCache.get(integrationID)
  if (cached) cached.value.activeID = credentialID
}

async function resolveIntegrationID(ctx, providerID = COMMANDCODE_PROVIDER_ID) {
  const cached = integrationCache.get(providerID)
  if (cached && Date.now() < cached.expires) return cached.id
  try {
    const provider = (await ctx.provider.get({ providerID })).data
    const integrationID = String(provider?.integrationID ?? providerID)
    integrationCache.set(providerID, { id: integrationID, expires: Date.now() + 60_000 })
    return integrationID
  } catch {
    return providerID
  }
}

async function listAccounts(ctx, integrationID, force = false) {
  if (!force) {
    const cached = accountsCache.get(integrationID)
    if (cached && cached.expires > Date.now()) return cached.value
  }
  let integration
  try {
    integration = (await ctx.integration.get({ integrationID })).data
  } catch {
    return { accounts: [], activeID: undefined }
  }
  const connections = Array.isArray(integration?.connections) ? integration.connections : []
  let activeID
  try {
    const active = await ctx.integration.connection.active(integrationID)
    activeID = active?.type === "credential" ? active.id : undefined
  } catch {}
  const accounts = connections
    .filter((connection) => connection && connection.type === "credential" && connection.method === "key")
    .map((connection) => ({
      id: connection.id,
      label: typeof connection.label === "string" && connection.label.length > 0 ? connection.label : connection.id,
      connection,
    }))
  const activeIndex = activeID ? accounts.findIndex((account) => account.id === activeID) : -1
  if (activeIndex > 0) accounts.unshift(accounts.splice(activeIndex, 1)[0])
  const value = { accounts, activeID }
  accountsCache.set(integrationID, { value, expires: Date.now() + ACCOUNTS_TTL_MS })
  return value
}

async function resolveKey(ctx, account) {
  const cached = keyCache.get(account.id)
  if (cached && cached.expires > Date.now()) return cached.key
  try {
    const value = await ctx.integration.connection.resolve(account.connection)
    if (value?.type !== "key" || typeof value.key !== "string" || value.key.length === 0) return undefined
    keyCache.set(account.id, { key: value.key, expires: Date.now() + KEY_TTL_MS })
    return value.key
  } catch {
    return undefined
  }
}

async function selectWithKey(ctx, integrationID, modelID) {
  const { accounts, activeID } = await listAccounts(ctx, integrationID)
  if (accounts.length === 0) return undefined
  const state = getState()
  const integration = ensureIntegration(state, integrationID)
  const sticky =
    integration.current && accounts.some((account) => account.id === integration.current)
      ? integration.current
      : activeID && accounts.some((account) => account.id === activeID)
        ? activeID
        : accounts[0].id
  const startIndex = accounts.findIndex((account) => account.id === sticky)
  const order = startIndex >= 0 ? [...accounts.slice(startIndex), ...accounts.slice(0, startIndex)] : [...accounts]
  for (const account of order) {
    if (!accountHealth(state, integrationID, account.id, modelID).healthy) continue
    const key = await resolveKey(ctx, account)
    if (key) return { account, key, activeID }
  }
  return undefined
}

function syncActive(ctx, integrationID, credentialID) {
  try {
    const activate = ctx?.credential?.activate
    if (typeof activate !== "function") return
    const result = activate.call(ctx.credential, { credentialID })
    markActiveCached(integrationID, credentialID)
    if (result && typeof result.catch === "function") {
      result.catch((error) =>
        log(`credential activate failed: ${error instanceof Error ? error.message : String(error)}`),
      )
    }
  } catch (error) {
    log(`credential activate failed: ${error instanceof Error ? error.message : String(error)}`)
  }
}

function applyAuth(headers, key) {
  if (!headers) return
  const value = `Bearer ${key}`
  if (typeof headers.set === "function") {
    headers.set("authorization", value)
    for (const name of ["x-api-key", "api-key", "x-goog-api-key", "anthropic-api-key", "x-stainless-api-key"]) {
      if (typeof headers.delete === "function") headers.delete(name)
    }
    return
  }
  headers["authorization"] = value
  delete headers["Authorization"]
  for (const name of ["x-api-key", "api-key", "x-goog-api-key", "anthropic-api-key", "x-stainless-api-key"]) {
    delete headers[name]
  }
}

function headerGet(headers, name) {
  if (!headers) return undefined
  if (typeof headers.get === "function") return headers.get(name) ?? undefined
  return headers[name] ?? headers[name.toLowerCase()]
}

function parseRetryAfter(headers) {
  const raw = headerGet(headers, "retry-after")
  if (!raw) return undefined
  const seconds = Number(raw)
  if (Number.isFinite(seconds)) return Math.max(0, seconds * 1000)
  const date = Date.parse(raw)
  if (Number.isFinite(date)) return Math.max(0, date - Date.now())
  return undefined
}

function clampRetryAfter(value) {
  if (value === undefined || !Number.isFinite(value) || value < 0) return undefined
  return Math.min(MAX_COOLDOWN, Math.max(1000, Math.round(value)))
}

function sessionModelKey(sessionID, model) {
  return `${sessionID ?? "?"}|${model?.providerID ?? ""}|${model?.id ?? "?"}`
}

const attemptsByRequest = new WeakMap()
const lastAttemptBySessionModel = new Map()
const lastFailureBySessionModel = new Map()
let lastTrackerPruneAt = 0

function pruneTrackers(now = Date.now()) {
  if (now - lastTrackerPruneAt < 5 * 60_000) return
  lastTrackerPruneAt = now
  const cutoff = now - 60 * 60_000
  for (const [key, attempt] of lastAttemptBySessionModel) {
    if (!attempt || attempt.at < cutoff) lastAttemptBySessionModel.delete(key)
  }
  for (const [key, failure] of lastFailureBySessionModel) {
    if (!failure || (failure.at ?? failure.attempt?.at ?? 0) < cutoff) lastFailureBySessionModel.delete(key)
  }
}

async function onRequest(ctx, event) {
  try {
    pruneTrackers()
    const model = event?.model
    if (!model || !providerIds.has(model.providerID)) return
    if (proxyUrl) {
      if (model.providerID !== COMMANDCODE_PROVIDER_ID) return
      rewriteRequestUrl(event.request, proxyUrl)
      applyProxyAuth(event.request?.headers, proxyToken || "proxy")
      return
    }
    const integrationID = await resolveIntegrationID(ctx, model.providerID)
    const selected = await selectWithKey(ctx, integrationID, model.id)
    if (!selected) return
    const state = getState()
    const integration = ensureIntegration(state, integrationID)
    if (integration.current !== selected.account.id) {
      integration.current = selected.account.id
      persist()
    }
    if (selected.activeID !== selected.account.id) syncActive(ctx, integrationID, selected.account.id)
    applyAuth(event.request?.headers, selected.key)
    const attempt = {
      sessionID: event.sessionID,
      providerID: model.providerID,
      integrationID,
      credentialID: selected.account.id,
      label: selected.account.label,
      modelID: model.id,
      kind: event.kind,
      at: Date.now(),
    }
    if (event.request) attemptsByRequest.set(event.request, attempt)
    const key = sessionModelKey(event.sessionID, model)
    lastAttemptBySessionModel.set(key, attempt)
    lastFailureBySessionModel.delete(key)
  } catch (error) {
    log(`http.request hook failed: ${error instanceof Error ? error.message : String(error)}`)
  }
}

function onResponse(event) {
  try {
    if (!event?.request) return
    const attempt = attemptsByRequest.get(event.request)
    if (!attempt) return
    attemptsByRequest.delete(event.request)
    if (attempt.kind !== "primary" && attempt.kind !== "compaction") return
    const key = sessionModelKey(event.sessionID ?? attempt.sessionID, event.model)
    const status = event.response?.status
    if (typeof status !== "number") return
    if (status >= 200 && status < 300) {
      lastFailureBySessionModel.delete(key)
      const usage = extractUsageFromResponse(event.response)
      if (usage) {
        const state = getState()
        const account = ensureAccount(state, attempt.integrationID, attempt.credentialID)
        const current = account.usage ?? {
          requests: 0,
          inputTokens: 0,
          outputTokens: 0,
          cacheReadTokens: 0,
          reasoningTokens: 0,
          updatedAt: Date.now(),
        }
        current.requests += 1
        current.inputTokens += usage.inputTokens
        current.outputTokens += usage.outputTokens
        current.cacheReadTokens += usage.cacheReadTokens
        current.reasoningTokens += usage.reasoningTokens
        current.updatedAt = Date.now()
        account.usage = current
        persist()
      }
      return
    }
    if (FAILOVER_STATUS.has(status)) {
      lastFailureBySessionModel.set(key, {
        attempt,
        status,
        retryAfterMs: parseRetryAfter(event.response?.headers),
        at: Date.now(),
      })
    } else {
      lastFailureBySessionModel.delete(key)
    }
  } catch (error) {
    log(`http.response hook failed: ${error instanceof Error ? error.message : String(error)}`)
  }
}

function errorText(error) {
  const parts = []
  if (typeof error?.message === "string") parts.push(error.message)
  const body = error?.response?.body
  if (typeof body === "string") parts.push(body)
  else if (body !== undefined) {
    try {
      parts.push(JSON.stringify(body))
    } catch {}
  }
  return parts.join("\n")
}

function redactMessage(value) {
  return String(value)
    .replace(/user_[A-Za-z0-9]+/g, "user_***")
    .replace(/Bearer\s+[A-Za-z0-9._-]+/gi, "Bearer ***")
}

function walkFind(value, key, depth) {
  if (!isRecord(value) || depth > 6) return undefined
  if (isRecord(value[key])) return value[key]
  for (const entry of Object.values(value)) {
    const found = walkFind(entry, key, depth + 1)
    if (found) return found
  }
  return undefined
}

function findRateLimit(error) {
  const candidates = []
  const body = error?.response?.body
  if (isRecord(body)) candidates.push(body)
  if (typeof body === "string") {
    try {
      candidates.push(JSON.parse(body))
    } catch {}
  }
  if (typeof error?.message === "string") {
    const start = error.message.indexOf("{")
    if (start >= 0) {
      try {
        candidates.push(JSON.parse(error.message.slice(start)))
      } catch {}
    }
  }
  for (const candidate of candidates) {
    const rateLimit = walkFind(candidate, "rateLimit", 0)
    if (isRecord(rateLimit)) return rateLimit
  }
  return undefined
}

function boundFuture(ms, now) {
  if (!Number.isFinite(ms)) return undefined
  const delta = ms - now
  if (delta <= 0) return undefined
  return delta > MAX_COOLDOWN ? now + MAX_COOLDOWN : ms
}

function parseResetAt(text, rateLimit, now) {
  if (typeof rateLimit?.reset === "number" && Number.isFinite(rateLimit.reset)) {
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
    const factor = unit.startsWith("d") ? DAY : unit.startsWith("h") ? HOUR : 60 * 1000
    const bounded = boundFuture(now + amount * factor, now)
    if (bounded !== undefined) return bounded
  }
  return undefined
}

function detectWindow(text, rateLimit) {
  const explicit = typeof rateLimit?.window === "string" ? rateLimit.window.toLowerCase() : ""
  if (explicit === "fivehour" || explicit === "five_hour" || explicit === "5h") return "five_hour"
  if (explicit === "weekly" || explicit === "week") return "weekly"
  if (explicit === "daily" || explicit === "day") return "daily"
  if (/usage limit for your plan/i.test(text)) return /weekly/i.test(text) ? "weekly" : "five_hour"
  if (/weekly|7[- ]?day|seven[- ]?day/i.test(text)) return "weekly"
  if (/five[- ]?hour|rolling\s*5|\b5[- ]?h(?:our)?s?\b/i.test(text)) return "five_hour"
  if (/daily|24[- ]?hour|\b24\s*h(?:our)?s?\b/i.test(text)) return "daily"
  if (/monthly|30[- ]?day|billing period/i.test(text)) return "monthly"
  if (
    /premium_credits_exhausted|usage_exceeded|insufficient\s+(?:credits?|quota|balance)|spend\s*cap|credit limit|extra usage|top up/i.test(
      text,
    )
  ) {
    return "billing"
  }
  return "unknown"
}

function durationFor(window) {
  switch (window) {
    case "five_hour":
      return 5 * HOUR
    case "weekly":
      return 7 * DAY
    case "daily":
      return DAY
    case "monthly":
    case "billing":
      return 30 * DAY
    default:
      return 5 * HOUR
  }
}

function classifyError(error, now = Date.now()) {
  const status =
    typeof error?.status === "number"
      ? error.status
      : typeof error?.statusCode === "number"
        ? error.statusCode
        : undefined
  const type = typeof error?.type === "string" ? error.type : ""
  const text = errorText(error)
  const message = redactMessage(typeof error?.message === "string" ? error.message : text).slice(0, 500)

  const rateLimit = findRateLimit(error)
  const window = detectWindow(text, rateLimit)
  const looksLikeQuota =
    /usage limit|quota|limit exhausted|premium_credits_exhausted|usage_exceeded|insufficient\s+(?:credits?|quota|balance)|spend\s*cap|credit limit|usage_not_included/i.test(
      text,
    )
  const isQuota =
    type === "provider.quota" ||
    status === 402 ||
    looksLikeQuota ||
    (status === 429 && rateLimit !== undefined && typeof rateLimit.window === "string")

  if (isQuota) {
    const resetAt = parseResetAt(text, rateLimit, now)
    const until = resetAt ?? now + durationFor(window)
    return { kind: "quota", reason: window, until, message }
  }

  if (/model_not_in_plan|model not in plan/i.test(text)) {
    return { kind: "model-block", reason: "model-not-in-plan", message }
  }

  if (type === "provider.auth" || status === 401 || status === 403) {
    return { kind: "disable", reason: type === "provider.auth" ? "permission" : `http-${status}`, message }
  }

  if (type === "provider.rate-limit" || status === 429) {
    const retryAfter = clampRetryAfter(typeof error?.retryAfterMs === "number" ? error.retryAfterMs : undefined)
    const resetAt = parseResetAt(text, rateLimit, now)
    return { kind: "cooldown", reason: "rate-limit", until: resetAt ?? now + (retryAfter ?? 60_000), message }
  }

  if (type === "provider.internal" || (status !== undefined && status >= 500)) {
    return { kind: "cooldown", reason: "server-error", until: now + 60_000, message }
  }

  return undefined
}

async function onRetry(ctx, event) {
  try {
    if (proxyUrl) return
    pruneTrackers()
    const model = event?.model
    if (!model || !providerIds.has(model.providerID)) return
    const key = sessionModelKey(event.sessionID, model)
    const failure = lastFailureBySessionModel.get(key)
    const attempt = failure?.attempt ?? lastAttemptBySessionModel.get(key)
    if (!attempt) return
    if (attempt.kind !== "primary" && attempt.kind !== "compaction") return
    const error = event.error ?? {}
    const classification = classifyError(
      {
        type: error.type,
        status: error.status,
        message: error.message,
        response: error.response,
        retryAfterMs: error.retryAfterMs ?? failure?.retryAfterMs,
      },
      Date.now(),
    )
    if (!classification) return

    const integrationID = await resolveIntegrationID(ctx, model.providerID ?? attempt.providerID)
    const state = getState()
    const account = ensureAccount(state, integrationID, attempt.credentialID)
    account.lastStatus = error.status
    account.lastErrorType = error.type
    account.lastErrorMessage = classification.message

    if (classification.kind === "disable") {
      account.disabled = true
      account.disabledReason = classification.reason
      account.disabledAt = Date.now()
      delete account.cooldownUntil
      delete account.cooldownReason
      log(`disabled ${attempt.label} (${classification.reason})`)
    } else if (classification.kind === "model-block") {
      account.blockedModels ??= {}
      account.blockedModels[attempt.modelID] = classification.reason
      log(`blocked model=${attempt.modelID} on ${attempt.label} (${classification.reason})`)
    } else if (classification.kind === "quota") {
      account.quota["*"] = {
        until: classification.until,
        reason: classification.reason,
        updatedAt: Date.now(),
        message: classification.message,
      }
      log(
        `quota ${attempt.label} model=${attempt.modelID} window=${classification.reason} until=${new Date(classification.until).toISOString()}`,
      )
    } else {
      account.cooldownUntil = classification.until
      account.cooldownReason = classification.reason
      log(
        `cooldown ${attempt.label} reason=${classification.reason} until=${new Date(classification.until).toISOString()}`,
      )
    }
    persist()
    lastFailureBySessionModel.delete(key)

    const next = await selectWithKey(ctx, integrationID, model.id)
    if (next?.account) {
      ensureIntegration(state, integrationID).current = next.account.id
      persist()
      if (next.activeID !== next.account.id) syncActive(ctx, integrationID, next.account.id)
      event.decision = { retry: true, delay: 0 }
      log(`switch ${attempt.label} -> ${next.account.label} model=${model.id}`)
    } else {
      log(`no healthy Command Code account remaining for model=${model.id}`)
    }
  } catch (error) {
    log(`retry hook failed: ${error instanceof Error ? error.message : String(error)}`)
  }
}

function formatState(state, integrationID, accounts, activeID) {
  const integration = ensureIntegration(state, integrationID)
  const now = Date.now()
  const lines = [`commandcode-fleet (${integrationID}):`]
  if (accounts.length === 0) {
    lines.push(`  no saved commandcode API-key accounts`)
    return lines.join("\n")
  }
  for (const account of accounts) {
    const accountState = ensureAccount(state, integrationID, account.id)
    const health = accountHealth(state, integrationID, account.id, "", now)
    const flags = []
    if (integration.current === account.id) flags.push("current")
    if (activeID === account.id) flags.push("native-active")
    if (accountState.disabled)
      flags.push(`disabled${accountState.disabledReason ? `:${accountState.disabledReason}` : ""}`)
    if (!health.healthy && !accountState.disabled) flags.push(health.reason)
    if (accountState.blockedModels && Object.keys(accountState.blockedModels).length > 0) {
      flags.push(`blocked-models:${Object.keys(accountState.blockedModels).join(",")}`)
    }
    const quotas = []
    for (const [scope, quota] of Object.entries(accountState.quota)) {
      if (quota.until > now) quotas.push(`${scope}:${quota.reason} until ${new Date(quota.until).toISOString()}`)
    }
    if (accountState.cooldownUntil && accountState.cooldownUntil > now) {
      quotas.push(
        `cooldown:${accountState.cooldownReason ?? "?"} until ${new Date(accountState.cooldownUntil).toISOString()}`,
      )
    }
    const last =
      accountState.lastStatus !== undefined
        ? ` last=${accountState.lastStatus}/${accountState.lastErrorType ?? ""}`
        : ""
    lines.push(
      `  ${account.label} (${account.id}) [${flags.join(", ") || "healthy"}]${quotas.length ? ` ${quotas.join("; ")}` : ""}${last}`,
    )
    if (accountState.usage && accountState.usage.requests > 0) {
      const usage = accountState.usage
      lines.push(
        `    usage: requests=${usage.requests} input=${usage.inputTokens} output=${usage.outputTokens} cache_read=${usage.cacheReadTokens} reasoning=${usage.reasoningTokens}`,
      )
    }
  }
  return lines.join("\n")
}

async function registerTool(ctx) {
  if (!ctx.tool?.transform) return
  await ctx.tool.transform((editor) => {
    editor.add({
      name: "commandcode_failover",
      description:
        "Inspect or manage sticky multi-account failover (status, use, enable, disable, reset, usage, health, dashboard) for a provider.",
      input: {
        type: "object",
        properties: {
          action: {
            type: "string",
            enum: ["status", "use", "enable", "disable", "reset", "usage", "health", "dashboard"],
          },
          providerID: { type: "string" },
          credentialID: { type: "string" },
          label: { type: "string" },
        },
        required: ["action"],
        additionalProperties: false,
      },
      execute: async (input) => {
        try {
          const data = isRecord(input) ? input : {}
          const action = typeof data.action === "string" ? data.action : "status"
          if (action === "usage") {
            const report = await fleetRequestJson("/usage")
            return { content: JSON.stringify(report, null, 2) }
          }
          if (action === "health") {
            const health = await fleetRequestJson("/healthz")
            return { content: JSON.stringify(health, null, 2) }
          }
          if (action === "dashboard") {
            const suffix = proxyToken ? `?token=${encodeURIComponent(proxyToken)}` : ""
            return { content: `Fleet dashboard: ${fleetProtocolUrl}/${suffix}` }
          }
          if (proxyUrl) {
            const accountsReport = await fleetRequestJson("/api/accounts")
            const fleetAccounts = Array.isArray(accountsReport?.accounts) ? accountsReport.accounts : []
            if (action === "status") return { content: JSON.stringify(accountsReport, null, 2) }
            const findFleetAccount = () => {
              const id = typeof data.credentialID === "string" ? data.credentialID : undefined
              const label = typeof data.label === "string" ? data.label.trim().toLowerCase() : undefined
              if (id) return fleetAccounts.find((account) => account.id === id || account.label === id)
              if (label) {
                return fleetAccounts.find((account) => String(account.label || account.id).toLowerCase() === label)
              }
              return undefined
            }
            if (action === "use" || action === "enable" || action === "disable") {
              const account = findFleetAccount()
              if (!account) return { content: "Provide credentialID or label from status." }
              const result = await fleetRequestJson(`/api/accounts/${encodeURIComponent(account.id)}/${action}`, "POST")
              return { content: JSON.stringify(result, null, 2) }
            }
            if (action === "reset") {
              const account = findFleetAccount()
              const path = account ? `/api/accounts/${encodeURIComponent(account.id)}/reset` : "/api/accounts/reset"
              const result = await fleetRequestJson(path, "POST")
              return { content: JSON.stringify(result, null, 2) }
            }
          }
          const providerID =
            typeof data.providerID === "string" && data.providerID.trim().length > 0
              ? data.providerID.trim()
              : providerIds.has(COMMANDCODE_PROVIDER_ID)
                ? COMMANDCODE_PROVIDER_ID
                : ([...providerIds][0] ?? COMMANDCODE_PROVIDER_ID)
          const integrationID = await resolveIntegrationID(ctx, providerID)
          const state = getState()
          const integration = ensureIntegration(state, integrationID)
          const { accounts, activeID } = await listAccounts(ctx, integrationID, true)
          const findAccount = () => {
            const id = typeof data.credentialID === "string" ? data.credentialID : undefined
            const label = typeof data.label === "string" ? data.label.trim().toLowerCase() : undefined
            if (id) return accounts.find((account) => account.id === id)
            if (label) return accounts.find((account) => account.label.toLowerCase() === label)
            return undefined
          }
          if (action === "status") return { content: formatState(state, integrationID, accounts, activeID) }
          if (action === "use") {
            const account = findAccount()
            if (!account) return { content: "Provide credentialID or label from status." }
            integration.current = account.id
            persist()
            return {
              content: `Current account: ${account.label}\n${formatState(state, integrationID, accounts, activeID)}`,
            }
          }
          if (action === "enable" || action === "disable") {
            const account = findAccount()
            if (!account) return { content: "Provide credentialID or label from status." }
            const accountState = ensureAccount(state, integrationID, account.id)
            accountState.disabled = action === "disable"
            if (action === "disable") {
              accountState.disabledReason = "manual"
              accountState.disabledAt = Date.now()
            } else {
              delete accountState.disabledReason
              delete accountState.disabledAt
              delete accountState.cooldownUntil
              delete accountState.cooldownReason
              accountState.quota = {}
              accountState.blockedModels = {}
            }
            persist()
            return { content: `${action}d ${account.label}\n${formatState(state, integrationID, accounts, activeID)}` }
          }
          if (action === "reset") {
            const account = findAccount()
            const targets = account
              ? [ensureAccount(state, integrationID, account.id)]
              : accounts.map((entry) => ensureAccount(state, integrationID, entry.id))
            for (const accountState of targets) {
              accountState.disabled = false
              delete accountState.disabledReason
              delete accountState.disabledAt
              delete accountState.cooldownUntil
              delete accountState.cooldownReason
              delete accountState.lastStatus
              delete accountState.lastErrorType
              delete accountState.lastErrorMessage
              accountState.quota = {}
              accountState.blockedModels = {}
            }
            persist()
            return {
              content: `${account ? `Reset ${account.label}` : "Reset all Command Code accounts"}\n${formatState(state, integrationID, accounts, activeID)}`,
            }
          }
          return { content: "Actions: status, use, enable, disable, reset, usage, health, dashboard." }
        } catch (error) {
          return { content: `commandcode-failover error: ${error instanceof Error ? error.message : String(error)}` }
        }
      },
    })
  })
}

export default {
  id: "commandcode-fleet",
  async server() {
    return {}
  },
  async setup(ctx) {
    providerIds = new Set(configuredProviders(ctx))
    proxyUrl = configuredProxyUrl(ctx)
    proxyToken = configuredProxyToken(ctx)
    fleetProtocolUrl = configuredFleetProtocolUrl(ctx)
    if (proxyUrl) log(`proxy mode enabled: ${proxyUrl}`)
    for (const providerID of providerIds) {
      try {
        await ctx.session.hook("http.request", (event) => onRequest(ctx, event), { providerID })
        await ctx.session.hook("http.response", (event) => onResponse(event), { providerID })
        await ctx.session.hook("retry", (event) => onRetry(ctx, event), { providerID })
      } catch (error) {
        log(`hook registration failed for ${providerID}: ${error instanceof Error ? error.message : String(error)}`)
      }
    }
    try {
      await registerTool(ctx)
    } catch (error) {
      log(`tool registration failed: ${error instanceof Error ? error.message : String(error)}`)
    }
    try {
      await ctx.model?.transform?.((editor) => {
        for (const model of editor.list(COMMANDCODE_PROVIDER_ID)) {
          if (typeof model.name === "string" && model.name.startsWith("[CMD] ")) {
            editor.update(COMMANDCODE_PROVIDER_ID, model.id, (entry) => {
              if (typeof entry.name === "string") entry.name = entry.name.replace(/^\[CMD\]\s*/, "")
            })
          }
        }
      })
    } catch (error) {
      log(`model name transform failed: ${error instanceof Error ? error.message : String(error)}`)
    }
    const controller = new AbortController()
    try {
      const subscribe = ctx?.event?.subscribe
      if (typeof subscribe === "function") {
        void (async () => {
          try {
            for await (const event of subscribe.call(ctx.event, { signal: controller.signal })) {
              const type = typeof event?.type === "string" ? event.type : ""
              if (/^(credential|integration|provider)\./.test(type)) invalidateCaches()
            }
          } catch {}
        })()
      }
    } catch {}
    return () => controller.abort()
  },
}

export {
  applyProxyAuth,
  classifyError,
  configuredFleetProtocolUrl,
  configuredProviders,
  configuredProxyToken,
  configuredProxyUrl,
  detectWindow,
  extractUsageFromResponse,
  parseResetAt,
  parseRetryAfter,
  rewriteRequestUrl,
}
