import assert from 'node:assert/strict'
import test from 'node:test'
import { resolveAccounts, resolvePoolConnection } from '../lib/index.js'

test('resolveAccounts maps declared accounts and default single account', () => {
  const single = resolveAccounts({}, [])
  assert.deepEqual([...single.keys()], ['commandcode'])
  assert.equal(single.get('commandcode')?.displayName, 'Command Code Go')
  assert.equal(String(single.get('commandcode')?.apiKeyEnv), 'COMMANDCODE_API_KEY')

  const multi = resolveAccounts(
    {
      accounts: {
        main: { displayName: 'Command Code 1', apiKeyEnv: 'KEY_ONE', maxTokens: 1234 },
        backup: { apiKeyEnv: 'KEY_TWO' },
      },
      maxTokens: 64000,
    },
    [],
  )
  assert.deepEqual([...multi.keys()], ['main', 'backup'])
  assert.equal(multi.get('main')?.displayName, 'Command Code 1')
  assert.equal(multi.get('main')?.maxTokens, 1234)
  assert.equal(multi.get('backup')?.displayName, 'backup')
  assert.equal(multi.get('backup')?.maxTokens, 64000)
})

test('resolvePoolConnection picks pooled display defaults and explicit overrides', () => {
  const pooled = resolvePoolConnection({ accounts: { a: {}, b: {} }, failover: true }, [])
  assert.equal(pooled.displayName, 'Command Code')
  assert.equal(pooled.baseURL, 'https://api.commandcode.ai')

  const named = resolvePoolConnection(
    { provider: 'pool', displayName: 'My Pool', accounts: {}, failover: true, http1: true },
    [],
  )
  assert.equal(named.displayName, 'My Pool')
  assert.equal(named.http1, true)

  const proxied = resolvePoolConnection({ proxyUrl: 'http://127.0.0.1:8788/' }, [])
  assert.equal(proxied.baseURL, 'http://127.0.0.1:8788')
  const proxiedAccounts = resolveAccounts({ proxyUrl: 'http://127.0.0.1:8788/', accounts: { a: {} } }, [])
  assert.equal(proxiedAccounts.get('a')?.baseURL, 'http://127.0.0.1:8788')
})
