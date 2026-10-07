import { test, expect } from './_fixture'

test('healthz returns 200 + ok', async ({ request, forge }) => {
  const r = await request.get(`${forge.baseURL}/healthz`)
  expect(r.status()).toBe(200)
  expect(await r.text()).toMatch(/^ok/)
})

test('readyz returns 200 with all checks ok', async ({ request, forge }) => {
  const r = await request.get(`${forge.baseURL}/readyz`)
  expect(r.status()).toBe(200)
  const j = await r.json()
  expect(j.status).toBe('ready')
  for (const check of Object.values(j.checks)) {
    expect(check).toBe('ok')
  }
})

test('audit log records repo.create after API create', async ({ request, forge }) => {
  await request.post(`${forge.baseURL}/api/repos`, {
    headers: { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf, 'Content-Type': 'application/json' },
    data: { name: 'audit-test', is_private: false },
  })
  const r = await request.get(`${forge.baseURL}/api/admin/audit`, {
    headers: { Cookie: forge.cookieJar },
  })
  expect(r.ok()).toBeTruthy()
  const events = await r.json()
  const found = events.find((e) => e.action === 'repo.create' && e.target_name === 'admin/audit-test')
  expect(found, 'repo.create event present in audit log').toBeTruthy()
})
