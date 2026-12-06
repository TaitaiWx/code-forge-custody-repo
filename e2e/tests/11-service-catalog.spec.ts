import { test, expect } from './_fixture'

test('initialize a private service, register it, and open its catalog entry', async ({ page, request, forge }) => {
  const created = await request.post(`${forge.baseURL}/api/repos`, {
    headers: { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf },
    data: { name: 'catalog-orders', is_private: true },
  })
  expect(created.ok()).toBeTruthy()

  await page.goto(`${forge.baseURL}/login`)
  await page.getByRole('textbox').first().fill('admin')
  await page.locator('input[type="password"]').fill('testpass1234')
  await page.getByRole('button', { name: /登录|Sign in/i }).click()
  await expect(page).toHaveURL(/\/repos/)

  await page.goto(`${forge.baseURL}/admin/catalog-orders/catalog`)
  await page.getByLabel(/负责团队或人员|Owning team or person/).fill('group:default/commerce')
  await page.getByRole('button', { name: /初始化服务模板|Initialize service template/ }).click()
  await expect(page.getByRole('link', { name: /catalog-info.yaml/ })).toBeVisible()
  await page.getByRole('button', { name: /登记到目录|Register in catalog/ }).click()
  await expect(page.getByRole('button', { name: /从目录移除|Remove from catalog/ })).toBeVisible()
  await expect.poll(async () => {
    const response = await page.request.get(`${forge.baseURL}/api/repos/admin/catalog-orders/pipelines`)
    const rows: { status: string }[] = response.ok() ? await response.json() : []
    return rows[0]?.status
  }, { timeout: 20_000 }).toBe('success')
  await page.reload()
  await expect(page.getByRole('link', { name: /最近流水线|Latest pipeline/ })).toHaveAttribute('href', /\/pipelines\/\d+$/)
  const api = `${forge.baseURL}/api/repos/admin/catalog-orders`
  const entry = await page.request.get(`${api}/catalog`)
  expect(entry.ok()).toBeTruthy()
  const { revision }: { revision: string } = await entry.json()
  const headers = { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf }
  const staging = await request.post(`${api}/environments`, { headers, data: { name: 'staging', require_approval: true } })
  expect(staging.ok()).toBeTruthy()
  const deployment = await request.post(`${api}/environments/staging/deployments`, {
    headers, data: { commit_sha: revision, branch: 'main' },
  })
  expect(deployment.ok()).toBeTruthy()
  await page.reload()
  await expect(page.getByRole('link', { name: /最近部署|Latest deployment/ })).toBeVisible()
  await expect(page.getByText(`staging · pending · ${revision.slice(0, 8)}`, { exact: true })).toBeVisible()

  await page.getByRole('link', { name: /^服务目录$|^Service catalog$/ }).first().click()
  await expect(page.getByRole('heading', { name: /^服务目录$|^Service catalog$/ })).toBeVisible()
  await expect(page.getByRole('link', { name: 'catalog-orders', exact: true })).toBeVisible()
  await expect(page.getByText('group:default/commerce', { exact: true })).toBeVisible()
})
