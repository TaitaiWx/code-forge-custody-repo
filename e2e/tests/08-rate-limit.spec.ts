import { bootForged, expect, shutdownForged, test } from './_fixture'

test('anonymous and signed-in requests on the same IP have separate budgets', async ({ request }) => {
  const forge = await bootForged({ rateLimit: { rps: 0.001, burst: 8 } })
  try {
    const admin = { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf }
    const created = await request.post(forge.baseURL + '/api/admin/users', {
      headers: admin,
      data: { username: 'budget-user', email: 'budget@example.test', password: 'budget-password' },
    })
    expect(created.status()).toBe(201)
    const repo = await request.post(forge.baseURL + '/api/repos', {
      headers: admin, data: { name: 'budget-public', is_private: false },
    })
    expect(repo.status()).toBe(201)
    const login = await fetch(forge.baseURL + '/api/auth/login', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ username: 'budget-user', password: 'budget-password' }),
    })
    expect(login.status).toBe(200)
    const cookie = login.headers.getSetCookie().find((value) => value.startsWith('forged_session='))
    expect(cookie).toBeDefined()
    await login.body?.cancel()
    const session = cookie!.split(';')[0]
    const repository = forge.baseURL + '/api/repos/admin/budget-public'

    // The anonymous API budget also applies outside search and discovery.
    let limited = 0
    for (let i = 0; i < 10; i++) {
      const response = await request.get(repository)
      if (response.status() === 429) {
        expect(response.headers()['retry-after']).toBe('1')
        limited++
      } else {
        expect(response.status()).toBe(200)
      }
    }
    expect(limited).toBeGreaterThan(0)

    for (let i = 0; i < 32; i++) {
      const response = await request.get(repository, { headers: { Cookie: session } })
      expect(response.status(), `account request ${i + 1}`).toBe(200)
    }
    const denied = await request.get(repository, { headers: { Cookie: session } })
    expect(denied.status()).toBe(429)
    expect(denied.headers()['retry-after']).toBe('1')
  } finally {
    await shutdownForged(forge)
  }
})
