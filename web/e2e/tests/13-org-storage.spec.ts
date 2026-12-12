import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { openBrowser } from '../browser.ts'
import { request, signIn } from '../request.ts'
import { assertVisible, eventually } from '../assertions.ts'
import { readFile } from 'node:fs/promises'

test('monthly organization usage is private and the current month stays open', async () => {
  const forge = await signIn(webURL, 'admin', adminPassword)
  const headers = { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf }
  const name = 'workspace-monthly-usage'
  const organization = await request.post(`${forge.baseURL}/api/orgs`, { headers, data: { name } })
  assert.equal(organization.status, 201)
  const month = new Date().toISOString().slice(0, 7)
  const base = `${forge.baseURL}/api/orgs/${name}/usage/monthly`
  const preview = await request.get(`${base}/${month}`, { headers })
  assert.equal(preview.status, 200)
  assert.partialDeepStrictEqual(preview.body, {
    month, finalized_at: null, storage_byte_days: '0',
    ci_local_run_ms: '0', ci_runner_run_ms: '0',
  })
  assert.equal((await request.get(`${base}/${month}`)).status, 401)
  assert.equal((await request.get(`${base}/2026-13`, { headers })).status, 400)
  assert.equal((await request.put(`${base}/${month}`, { headers })).status, 409)

  const other = await request.post(`${forge.baseURL}/api/admin/users`, {
    headers, data: { username: 'other-statement-user', email: 'other@example.test', password: 'statement-test-password' },
  })
  assert.equal(other.status, 201)
  const otherSession = await signIn(forge.baseURL, 'other-statement-user', 'statement-test-password')
  await request.get(`${base}/${month}`, { headers: { Cookie: otherSession.cookieJar } }).expect(403)
})

test('site admin can configure organization storage and see usage', async (context) => {
  const forge = await signIn(webURL, 'admin', adminPassword)
  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  const usageAPI = '/api/orgs/workspace-storage/usage'
  const reportRequests = new Set<string>()
  const network = await page.context().newCDPSession(page)
  await network.send('Network.enable')
  network.on('Network.requestWillBeSent', ({ request }) => {
    const path = new URL(request.url).pathname
    if (path === usageAPI || path.startsWith(usageAPI + '/')) reportRequests.add(path)
  })
  const response = await request.post(`${forge.baseURL}/api/orgs`, {
    headers: { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf },
    data: { name: 'workspace-storage' },
  })
  assert.equal(response.status, 201)

  await page.goto(`${forge.baseURL}/login`)
  await page.getByRole('textbox').first().fill('admin')
  await page.locator('input[type="password"]').fill(adminPassword)
  await page.getByRole('button', { name: /^登录$|^Sign in$/i }).click()
  await eventually(() => assert.match(page.url(), /\/repos/))
  await page.goto(`${forge.baseURL}/orgs/workspace-storage`)
  const main = page.getByRole('main')
  await main.getByRole('link', { name: /^(设置|Settings)$/ }).click()
  await main.getByRole('link', { name: /^(存储|Storage)$/ }).click()

  const storage = page.getByRole('region', { name: /存储用量与配额|Storage usage and quota/ })
  const quota = storage.getByLabel(/存储配额|Storage quota/)
  await eventually(async () => assert.equal(await quota.value(), '0'))
  await quota.fill('1048576')
  const saved = page.waitForResponse((response) => response.request().method() === 'PUT' && response.url().endsWith('/storage'))
  await storage.getByRole('button', { name: /^保存$|^Save$/ }).click()
  assert.equal((await saved).status(), 204)
  await page.reload()
  await eventually(async () => assert.equal(await quota.value(), '1048576'))
  await assertVisible(storage.getByText(/^Git$/))
  await assertVisible(storage.getByText(/^CI 缓存$|^CI cache$/))
  await assertVisible(storage.getByText(/^包仓库$|^Package registry$/))

  const usage = storage.getByRole('region', { name: /^用量历史$|^Usage history$/ })
  const statement = storage.getByRole('region', { name: /^月度用量对账$|^Monthly usage statements$/ })
  assert.deepEqual([...reportRequests], [])
  await storage.getByRole('button', { name: /^(用量历史|Usage history)$/ }).click()
  const today = new Date().toISOString().slice(0, 10)
  await usage.getByLabel(/^开始日期$|^Start date$/).fill(today)
  await usage.getByLabel(/^结束日期$|^End date$/).fill(today)
  const queried = page.waitForResponse((response) => response.url().includes('/usage?from=' + today))
  await usage.getByRole('button', { name: /^查询用量$|^Apply dates$/ }).click()
  assert.equal((await queried).status(), 200)
  const downloading = page.waitForDownload()
  await usage.getByRole('link', { name: /^导出 CSV$|^Export CSV$/ }).click()
  const download = await downloading
  const csv = await readFile(await download.path(), 'utf8')
  assert.ok(csv.includes('org_id,date_utc,storage_observed_at'))
  assert.equal((csv.trimEnd().split('\n')).length, 2)
  assert.ok(csv.includes(today))
  assert.deepEqual([...reportRequests], [usageAPI])
  await storage.getByRole('button', { name: /^(月度用量对账|Monthly usage statements)$/ }).click()
  await assertVisible(statement.getByText(/^用量预览$|^Usage preview$/))
  await assertVisible(statement.getByRole('link', { name: /^导出 JSON$|^Export JSON$/ }))
  assert.deepEqual([...reportRequests], [usageAPI, usageAPI + '/monthly/' + today.slice(0, 7)])

  const artifactPath = '/api/registry/maven/workspace-storage/com/example/sample/1.0/sample.jar'
  const published = await request.put(forge.baseURL + artifactPath, {
    headers: { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf },
    data: Buffer.from('sample'),
  })
  assert.equal(published.status, 201)
  await page.getByRole('link', { name: /^包仓库$|^Package registry$/ }).last().click()
  await assertVisible(page.getByText('com.example/sample'))
})
