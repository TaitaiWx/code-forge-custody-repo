import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, rateLimitURL } from '../config.ts'
import { request, signIn } from '../request.ts'

test('anonymous and signed-in requests on the same IP have separate budgets', async () => {
  const forge = await signIn(rateLimitURL(), 'admin', adminPassword)
  const admin = { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf }
  const created = await request.post(forge.baseURL + '/api/admin/users', {
    headers: admin,
    data: { username: 'budget-user', email: 'budget@example.test', password: 'budget-password' },
  })
  assert.equal(created.status, 201)
  const repo = await request.post(forge.baseURL + '/api/repos', {
    headers: admin, data: { name: 'budget-public', is_private: false },
  })
  assert.equal(repo.status, 201)
  const signedIn = await signIn(forge.baseURL, 'budget-user', 'budget-password')
  const session = signedIn.cookieJar
  const repository = forge.baseURL + '/api/repos/admin/budget-public'

  // The anonymous API budget also applies outside search and discovery.
  let limited = 0
  for (let i = 0; i < 10; i++) {
    const response = await request.get(repository)
    if (response.status === 429) {
      assert.equal(response.headers['retry-after'], '1')
      limited++
    } else {
      assert.equal(response.status, 200)
    }
  }
  assert.ok(limited > 0)

  for (let i = 0; i < 32; i++) {
    const response = await request.get(repository, { headers: { Cookie: session } })
    assert.equal(response.status, 200, `account request ${i + 1}`)
  }
  const denied = await request.get(repository, { headers: { Cookie: session } })
  assert.equal(denied.status, 429)
  assert.equal(denied.headers['retry-after'], '1')

})
