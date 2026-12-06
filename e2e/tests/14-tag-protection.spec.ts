import { test, expect } from './_fixture'

test('repository admin configures protection and manages a matching tag', async ({ page, request, forge }) => {
  const headers = { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf }
  const repo = forge.baseURL + '/admin/tag-protection'
  const api = forge.baseURL + '/api/repos/admin/tag-protection'
  expect((await request.post(forge.baseURL + '/api/repos', {
    headers, data: { name: 'tag-protection', is_private: true },
  })).status()).toBe(201)
  expect((await request.post(api + '/init', { headers, data: {} })).status()).toBe(201)

  await page.goto(forge.baseURL + '/login')
  await page.getByRole('textbox').first().fill('admin')
  await page.locator('input[type="password"]').fill('testpass1234')
  await page.getByRole('button', { name: /登录|Sign in/i }).click()
  await expect(page).toHaveURL(/\/repos/)
  await page.goto(repo + '/settings')

  const rules = page.getByRole('region', { name: /^标签保护$|^Tag protection$/ })
  await rules.getByLabel(/标签名或通配模式|Tag name or wildcard/).fill('release/*')
  await rules.getByRole('button', { name: /^保存$|^Save$/ }).click()
  await expect(rules.getByText('release/*', { exact: true })).toBeVisible()
  await rules.getByRole('link', { name: /查看标签|View tags/ }).click()
  await expect(page).toHaveURL(/\/branches\?tab=tags/)

  const tag = 'release/v1'
  await page.getByLabel(/^标签名$|^Tag name$/).fill(tag)
  await page.getByRole('button', { name: /^创建标签$|^Create tag$/ }).click()
  await expect(page.getByText(tag, { exact: true })).toBeVisible()
  await expect(page.getByText(/^受保护$|^Protected$/)).toBeVisible()

  await page.getByRole('button', { name: /^删除$|^Delete$/ }).click()
  const dialog = page.getByRole('dialog')
  const confirmed = dialog.getByRole('button', { name: /^确认$|^Confirm$/ })
  await expect(confirmed).toBeDisabled()
  await dialog.getByRole('textbox').fill(tag)
  await confirmed.click()
  await expect(page.getByText(tag, { exact: true })).toHaveCount(0)
  const protection = await request.get(api + '/tag-protections', { headers })
  expect(await protection.json()).toEqual([expect.objectContaining({ pattern: 'release/*' })])
})
