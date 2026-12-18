import assert from "node:assert/strict"
import test from "node:test"
import plugin, {
  applyProxyAuth,
  classifyError,
  configuredFleetProtocolUrl,
  configuredProviders,
  configuredProxyUrl,
  detectWindow,
  extractUsageFromResponse,
  parseResetAt,
  rewriteRequestUrl,
} from "../index.js"

const now = Date.now()

test("exports a callable plugin with v1 and v2 entries", () => {
  assert.equal(plugin.id, "commandcode-fleet")
  assert.equal(typeof plugin.setup, "function")
  assert.equal(typeof plugin.server, "function")
})

test("classifies quota windows and permission failures", () => {
  const quota = classifyError(
    {
      type: "provider.rate-limit",
      status: 429,
      message: "usage limit for your plan",
      response: {
        body: JSON.stringify({
          error: {
            code: "RATE_LIMITED",
            rateLimit: { window: "fiveHour", reset: Math.floor((now + 3_600_000) / 1000) },
          },
        }),
      },
    },
    now,
  )
  assert.equal(quota?.kind, "quota")
  assert.equal(quota?.reason, "five_hour")
  assert.ok((quota?.until ?? 0) > now)

  const weekly = classifyError({ type: "provider.quota", status: 429, message: "weekly usage limit" }, now)
  assert.equal(weekly?.kind, "quota")
  assert.equal(weekly?.reason, "weekly")

  const permission = classifyError(
    { type: "provider.auth", status: 403, message: "MODEL_NOT_IN_PLAN: Model not in plan" },
    now,
  )
  assert.equal(permission?.kind, "model-block")
  assert.equal(permission?.reason, "model-not-in-plan")

  const premium = classifyError(
    { type: "provider.auth", status: 403, message: "PREMIUM_CREDITS_EXHAUSTED: top up" },
    now,
  )
  assert.equal(premium?.kind, "quota")
  assert.equal(premium?.reason, "billing")

  const burst = classifyError({ type: "provider.rate-limit", status: 429, message: "too many requests" }, now)
  assert.equal(burst?.kind, "cooldown")

  assert.equal(classifyError({ type: "provider.invalid", status: 400, message: "bad request" }, now), undefined)
})

test("parses reset timestamps and windows", () => {
  assert.equal(detectWindow("usage limit for your plan", undefined), "five_hour")
  assert.equal(detectWindow("weekly usage limit", undefined), "weekly")
  assert.equal(detectWindow("5-hour limit", undefined), "five_hour")
  assert.equal(parseResetAt("resets in 2h", undefined, now), now + 2 * 60 * 60 * 1000)
  const iso = new Date(now + 60 * 60 * 1000).toISOString()
  assert.ok(parseResetAt(`resets at ${iso}`, undefined, now) > now)
})

test("resolves configured provider lists from options, env and defaults", () => {
  assert.deepEqual(configuredProviders({ options: { providers: ["commandcode", "deepseek"] } }), [
    "commandcode",
    "deepseek",
  ])
  assert.deepEqual(configuredProviders({ options: { providers: "commandcode, zai-coding-plan" } }), [
    "commandcode",
    "zai-coding-plan",
  ])
  const previous = process.env.COMMANDCODE_FLEET_PROVIDERS
  try {
    process.env.COMMANDCODE_FLEET_PROVIDERS = "deepseek, groq"
    assert.deepEqual(configuredProviders({}), ["deepseek", "groq"])
    delete process.env.COMMANDCODE_FLEET_PROVIDERS
    assert.deepEqual(configuredProviders({}), ["commandcode", "deepseek"])
  } finally {
    if (previous === undefined) delete process.env.COMMANDCODE_FLEET_PROVIDERS
    else process.env.COMMANDCODE_FLEET_PROVIDERS = previous
  }
})

test("proxy mode rewrites request URLs and placeholder auth", () => {
  assert.equal(configuredProxyUrl({ options: { proxyUrl: "http://127.0.0.1:8788/" } }), "http://127.0.0.1:8788")
  const request = { url: "https://api.commandcode.ai/alpha/generate?x=1" }
  assert.equal(rewriteRequestUrl(request, "http://127.0.0.1:8788"), true)
  assert.equal(request.url, "http://127.0.0.1:8788/alpha/generate?x=1")
  const headers = { Authorization: "Bearer real", "x-api-key": "real", authorization: "Bearer old" }
  applyProxyAuth(headers, "proxy-token")
  assert.equal(headers.authorization, "Bearer proxy-token")
  assert.equal(headers["x-api-key"], undefined)
  assert.equal(headers.Authorization, undefined)
  assert.equal(configuredFleetProtocolUrl({ options: { proxyUrl: "http://127.0.0.1:8788" } }), "http://127.0.0.1:8787")
})

test("extracts usage from response bodies and SSE streams", () => {
  const response = extractUsageFromResponse({
    body: JSON.stringify({ usage: { prompt_tokens: 10, completion_tokens: 4 } }),
  })
  assert.deepEqual(response, { inputTokens: 10, outputTokens: 4, cacheReadTokens: 0, reasoningTokens: 0 })
  const sse = extractUsageFromResponse({
    body: 'data: {"choices":[{"delta":{}}]}\n\ndata: {"usage":{"prompt_tokens":7,"completion_tokens":3}}\n\ndata: [DONE]\n\n',
  })
  assert.equal(sse?.inputTokens, 7)
  assert.equal(sse?.outputTokens, 3)
  assert.equal(extractUsageFromResponse({ body: "{}" }), undefined)
})

test("proxy mode hooks rewrite OpenCode requests without local credential lookup", async () => {
  const hooks = {}
  const tools = []
  const fakeContext = (options) => ({
    options,
    session: {
      hook: (name, handler) => {
        hooks[name] = handler
      },
    },
    tool: { transform: async (fn) => fn({ add: (tool) => tools.push(tool) }) },
    model: { transform: async (fn) => fn({ list: () => [], update() {} }) },
    event: { subscribe: () => ({ [Symbol.asyncIterator]: async function* () {} }) },
  })
  const dispose = await plugin.setup(
    fakeContext({
      providers: ["commandcode"],
      proxyUrl: "http://127.0.0.1:8788",
      proxyToken: "proxy-token",
    }),
  )
  try {
    assert.equal(typeof dispose, "function")
    assert.ok(tools.some((tool) => tool.name === "commandcode_failover"))
    const event = {
      model: { providerID: "commandcode", id: "model-one" },
      request: {
        url: "https://api.commandcode.ai/alpha/generate?trace=1",
        headers: { Authorization: "Bearer real", "x-api-key": "real" },
      },
    }
    await hooks["http.request"](event)
    assert.equal(event.request.url, "http://127.0.0.1:8788/alpha/generate?trace=1")
    assert.equal(event.request.headers.authorization, "Bearer proxy-token")
    assert.equal(event.request.headers["x-api-key"], undefined)
  } finally {
    dispose()
    await plugin.setup(
      fakeContext({
        providers: ["commandcode"],
        proxyUrl: "",
      }),
    )
  }
})
