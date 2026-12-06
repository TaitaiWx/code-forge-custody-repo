import { readFile } from 'node:fs/promises'
import { test, expect } from './_fixture'

test('monthly organization usage is private and the current month stays open', async ({ request, forge }) => {
  const headers = { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf }
  const name = 'workspace-monthly-usage'
  const organization = await request.post(`${forge.baseURL}/api/orgs`, { headers, data: { name } })
  expect(organization.status()).toBe(201)
  const month = new Date().toISOString().slice(0, 7)
  const base = `${forge.baseURL}/api/orgs/${name}/usage/monthly`
  const preview = await request.get(`${base}/${month}`, { headers })
  expect(preview.status()).toBe(200)
  expect(await preview.json()).toMatchObject({
    month, finalized_at: null, storage_byte_days: '0',
    ci_local_run_ms: '0', ci_runner_run_ms: '0',
  })
  expect((await request.get(`${base}/${month}`)).status()).toBe(401)
  expect((await request.get(`${base}/2026-13`, { headers })).status()).toBe(400)
  expect((await request.put(`${base}/${month}`, { headers })).status()).toBe(409)

  const other = await request.post(`${forge.baseURL}/api/admin/users`, {
    headers, data: { username: 'other-statement-user', email: 'other@example.test', password: 'fixture-statement-password' },
  })
  expect(other.status()).toBe(201)
  const login = await request.post(`${forge.baseURL}/api/auth/login`, {
    data: { username: 'other-statement-user', password: 'fixture-statement-password' },
  })
  expect(login.status()).toBe(200)
  expect((await request.get(`${base}/${month}`)).status()).toBe(403)
})

test('site admin can configure organization storage and see usage', async ({ page, request, forge }) => {
  const response = await request.post(`${forge.baseURL}/api/orgs`, {
    headers: { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf },
    data: { name: 'workspace-storage' },
  })
  expect(response.status()).toBe(201)

  await page.goto(`${forge.baseURL}/login`)
  await page.getByRole('textbox').first().fill('admin')
  await page.locator('input[type="password"]').fill('testpass1234')
  await page.getByRole('button', { name: /登录|Sign in/i }).click()
  await expect(page).toHaveURL(/\/repos/)
  await page.goto(`${forge.baseURL}/orgs/workspace-storage`)

  const storage = page.getByRole('region', { name: /存储用量与配额|Storage usage and quota/ })
  const quota = storage.getByLabel(/存储配额|Storage quota/)
  await expect(quota).toHaveValue('0')
  await quota.fill('1048576')
  const saved = page.waitForResponse((response) => response.request().method() === 'PUT' && response.url().endsWith('/storage'))
  await storage.getByRole('button', { name: /^保存$|^Save$/ }).click()
  expect((await saved).status()).toBe(204)
  await page.reload()
  await expect(quota).toHaveValue('1048576')
  await expect(storage.getByText(/^Git$/)).toBeVisible()
  await expect(storage.getByText(/^CI 缓存$|^CI cache$/)).toBeVisible()
  await expect(storage.getByText(/^包仓库$|^Package registry$/)).toBeVisible()

  const usage = storage.getByRole('region', { name: /^用量历史$|^Usage history$/ })
  const today = new Date().toISOString().slice(0, 10)
  await usage.getByLabel(/^开始日期$|^Start date$/).fill(today)
  await usage.getByLabel(/^结束日期$|^End date$/).fill(today)
  const queried = page.waitForResponse((response) => response.url().includes('/usage?from=' + today))
  await usage.getByRole('button', { name: /^查询用量$|^Apply dates$/ }).click()
  expect((await queried).status()).toBe(200)
  const downloading = page.waitForEvent('download')
  await usage.getByRole('link', { name: /^导出 CSV$|^Export CSV$/ }).click()
  const download = await downloading
  const csv = await readFile(await download.path(), 'utf8')
  expect(csv).toContain('org_id,date_utc,storage_observed_at')
  expect(csv.trimEnd().split('\n')).toHaveLength(2)
  expect(csv).toContain(today)
  const statement = storage.getByRole('region', { name: /^月度用量对账$|^Monthly usage statements$/ })
  await expect(statement.getByText(/^用量预览$|^Usage preview$/)).toBeVisible()
  await expect(statement.getByRole('link', { name: /^导出 JSON$|^Export JSON$/ })).toBeVisible()

  const artifactPath = '/api/registry/maven/workspace-storage/com/example/fixture/1.0/fixture.jar'
  const published = await request.put(forge.baseURL + artifactPath, {
    headers: { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf },
    data: Buffer.from('fixture'),
  })
  expect(published.status()).toBe(201)
  await page.getByRole('link', { name: /^包仓库$|^Package registry$/ }).last().click()
  await expect(page.getByText('com.example/fixture')).toBeVisible()
})
