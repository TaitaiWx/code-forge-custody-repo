import { test, expect } from './_fixture'
import { readFile } from 'node:fs/promises'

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
  const events: { action: string; target_name: string }[] = await r.json()
  const found = events.find((e) => e.action === 'repo.create' && e.target_name === 'admin/audit-test')
  expect(found, 'repo.create event present in audit log').toBeTruthy()
})

test('site admin downloads filtered membership audit events', async ({ request, page, forge }) => {
  const headers = { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf }
  const org = await request.post(`${forge.baseURL}/api/orgs`, { headers, data: { name: 'audit-browser-team' } })
  expect(org.status()).toBe(201)
  const user = await request.post(`${forge.baseURL}/api/admin/users`, {
    headers,
    data: { username: 'audit-browser-user', email: 'audit-browser@example.test', password: 'fixture-password' },
  })
  expect(user.status()).toBe(201)
  const members = `${forge.baseURL}/api/orgs/audit-browser-team/members`
  expect((await request.post(members, { headers, data: { username: 'audit-browser-user', role: 'member' } })).status()).toBe(204)
  expect((await request.delete(`${members}/audit-browser-user`, { headers })).status()).toBe(204)

  await page.context().addCookies(forge.cookieJar.split('; ').map((cookie) => {
    const split = cookie.indexOf('=')
    return { name: cookie.slice(0, split), value: cookie.slice(split + 1), url: forge.baseURL }
  }))
  await page.goto(`${forge.baseURL}/admin/audit`)
  await page.getByLabel('action', { exact: true }).fill('org.member.remove')
  await page.getByLabel('target_type', { exact: true }).selectOption('org')
  await page.getByRole('button', { name: /刷新|Refresh/ }).click()
  const exportLink = page.getByRole('link', { name: /导出最近 200 条 CSV|Export latest 200 as CSV/ })
  await expect(exportLink).toHaveAttribute('href', /action=org\.member\.remove.*target_type=org/)
  const [download] = await Promise.all([
    page.waitForEvent('download'),
    exportLink.click(),
  ])
  expect(download.suggestedFilename()).toBe('forged-audit-events.csv')
  const csv = await readFile(await download.path(), 'utf8')
  expect(csv).toContain('org.member.remove,org,')
  expect(csv).toContain('audit-browser-user')
  expect(csv).not.toContain('org.member.add')
})
