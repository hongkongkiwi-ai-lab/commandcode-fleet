import assert from 'node:assert/strict'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import test from 'node:test'
import { classifyFailoverError, FailoverPool } from '../lib/failover.js'

const now = Date.now()
const mkAccount = (id) => ({ id, connection: {}, resolveApiKey: async () => `key-${id}` })

test('classifies Command Code failures', () => {
  const quota = classifyFailoverError(
    {
      code: 'RATE_LIMIT',
      failure: { status: 429 },
      message: 'usage limit for your plan',
      providerResponseBody: JSON.stringify({
        error: { rateLimit: { window: 'fiveHour', reset: Math.floor((now + 3_600_000) / 1000) } },
      }),
    },
    now,
  )
  assert.equal(quota?.kind, 'quota')
  assert.equal(quota?.reason, 'five_hour')
  assert.ok((quota?.until ?? 0) > now)

  const permission = classifyFailoverError(
    { code: 'PERMISSION', failure: { status: 403 }, message: 'MODEL_NOT_IN_PLAN: x' },
    now,
  )
  assert.deepEqual(
    { kind: permission?.kind, reason: permission?.reason },
    { kind: 'model-block', reason: 'model-not-in-plan' },
  )

  const quota403 = classifyFailoverError(
    { code: 'AUTH', failure: { status: 403 }, message: 'PREMIUM_CREDITS_EXHAUSTED: top up' },
    now,
  )
  assert.equal(quota403?.kind, 'quota')
  assert.equal(quota403?.reason, 'billing')

  const burst = classifyFailoverError(
    { code: 'RATE_LIMIT', failure: { status: 429 }, message: 'too many requests' },
    now,
  )
  assert.equal(burst?.kind, 'cooldown')

  assert.equal(
    classifyFailoverError({ code: 'INVALID_REQUEST', failure: { status: 400 }, message: 'bad request' }, now),
    undefined,
  )
})

test('sticky order drains current account then rotates back', () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'dsh-failover-test-'))
  const statePath = path.join(dir, 'state.json')
  try {
    const pool = new FailoverPool({ statePath })
    const a = mkAccount('a')
    const b = mkAccount('b')
    assert.deepEqual(
      pool.order('commandcode', 'model', [a, b]).map((x) => x.id),
      ['a', 'b'],
    )
    pool.recordFailure('commandcode', 'model', 'a', {
      code: 'RATE_LIMIT',
      failure: { status: 429 },
      message: 'usage limit for your plan',
      providerResponseBody: JSON.stringify({
        error: { rateLimit: { window: 'weekly', reset: Math.floor((now + 7_200_000) / 1000) } },
      }),
    })
    assert.deepEqual(
      pool.order('commandcode', 'model', [a, b]).map((x) => x.id),
      ['b'],
    )
    pool.recordFailure('commandcode', 'model', 'b', {
      code: 'PERMISSION',
      failure: { status: 403 },
      message: 'MODEL_NOT_IN_PLAN: x',
    })
    // Both unavailable: adapter tries them in sticky order and surfaces the error.
    assert.deepEqual(
      pool.order('commandcode', 'model', [a, b]).map((x) => x.id),
      ['b', 'a'],
    )
  } finally {
    fs.rmSync(dir, { recursive: true, force: true })
  }
})

test('records embedded usage totals per account', () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'dsh-failover-usage-test-'))
  const statePath = path.join(dir, 'state.json')
  try {
    const pool = new FailoverPool({ statePath })
    pool.recordUsage('commandcode', 'a', { inputTokens: 100, outputTokens: 20, cacheReadTokens: 5, reasoningTokens: 3 })
    const saved = JSON.parse(fs.readFileSync(statePath, 'utf8'))
    const usage = saved.integrations.commandcode.accounts.a.usage
    assert.equal(usage.requests, 1)
    assert.equal(usage.inputTokens, 100)
    assert.equal(usage.outputTokens, 20)
    assert.equal(usage.cacheReadTokens, 5)
    assert.equal(usage.reasoningTokens, 3)
  } finally {
    fs.rmSync(dir, { recursive: true, force: true })
  }
})
