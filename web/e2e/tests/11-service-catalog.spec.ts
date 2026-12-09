import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { openBrowser } from '../browser.ts'
import { request, signIn } from '../request.ts'
import { assertVisible, eventually } from '../assertions.ts'

test('initialize a private service, register it, and open its catalog entry', async (context) => {
  const forge = await signIn(webURL, 'admin', adminPassword)
  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  const created = await request.post(`${forge.baseURL}/api/repos`, {
    headers: { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf },
    data: { name: 'catalog-orders', is_private: true },
  })
  assert.ok(created.ok)

  await page.goto(`${forge.baseURL}/login`)
  await page.getByRole('textbox').first().fill('admin')
  await page.locator('input[type="password"]').fill(adminPassword)
  await page.getByRole('button', { name: /^登录$|^Sign in$/i }).click()
  await eventually(() => assert.match(page.url(), /\/repos/))

  await page.goto(`${forge.baseURL}/admin/catalog-orders/catalog`)
  await page.getByLabel(/负责团队或人员|Owning team or person/).fill('group:default/commerce')
  await page.getByRole('button', { name: /初始化服务模板|Initialize service template/ }).click()
  await assertVisible(page.getByRole('link', { name: /catalog-info.yaml/ }))
  await page.getByRole('button', { name: /登记到目录|Register in catalog/ }).click()
  await assertVisible(page.getByRole('button', { name: /从目录移除|Remove from catalog/ }))
  await eventually(async () => {
    const response = await page.request.get(`${forge.baseURL}/api/repos/admin/catalog-orders/pipelines`)
    const rows = response.ok ? response.body as { status: string }[] : []
    assert.equal(rows[0]?.status, 'success')
  }, 20_000)
  await page.reload()
  await eventually(async () => assert.match(await page.getByRole('link', { name: /最近流水线|Latest pipeline/ }).attribute('href') ?? '', /\/pipelines\/\d+$/))
  const api = `${forge.baseURL}/api/repos/admin/catalog-orders`
  const entry = await page.request.get(`${api}/catalog`)
  assert.ok(entry.ok)
  const { revision } = entry.body as { revision: string }
  const headers = { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf }
  const staging = await request.post(`${api}/environments`, { headers, data: { name: 'staging', require_approval: true } })
  assert.ok(staging.ok)
  const deployment = await request.post(`${api}/environments/staging/deployments`, {
    headers, data: { commit_sha: revision, branch: 'main' },
  })
  assert.ok(deployment.ok)
  await page.reload()
  await assertVisible(page.getByRole('link', { name: /最近部署|Latest deployment/ }))
  await assertVisible(page.getByText(`staging · pending · ${revision.slice(0, 8)}`, { exact: true }))

  await page.getByRole('link', { name: /^服务目录$|^Service catalog$/ }).first().click()
  await assertVisible(page.getByRole('heading', { name: /^服务目录$|^Service catalog$/ }))
  await assertVisible(page.getByText('group:default/commerce', { exact: true }))
  const services = page.getByRole('list', { name: /^服务目录$|^Service catalog$/ })
  await services.getByRole('link', { name: 'catalog-orders', exact: true }).first().click()
  await eventually(() => assert.equal(new URL(page.url()).pathname, '/admin/catalog-orders/catalog'))
  await assertVisible(page.getByRole('button', { name: /从目录移除|Remove from catalog/ }))
})
