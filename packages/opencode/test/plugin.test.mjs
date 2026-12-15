import assert from "node:assert/strict"
import test from "node:test"
import plugin, { classifyError, configuredProviders, detectWindow, parseResetAt } from "../index.js"

const now = Date.now()

test("exports a callable plugin with v1 and v2 entries", () => {
  assert.equal(plugin.id, "multi-commandcode-provider")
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
  assert.equal(permission?.kind, "disable")
  assert.equal(permission?.reason, "permission")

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
  const previous = process.env.MULTI_COMMANDCODE_PROVIDERS
  try {
    process.env.MULTI_COMMANDCODE_PROVIDERS = "deepseek, groq"
    assert.deepEqual(configuredProviders({}), ["deepseek", "groq"])
    delete process.env.MULTI_COMMANDCODE_PROVIDERS
    assert.deepEqual(configuredProviders({}), ["commandcode", "deepseek"])
  } finally {
    if (previous === undefined) delete process.env.MULTI_COMMANDCODE_PROVIDERS
    else process.env.MULTI_COMMANDCODE_PROVIDERS = previous
  }
})
