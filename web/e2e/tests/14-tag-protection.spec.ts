import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { openBrowser } from '../browser.ts'
import { request, signIn } from '../request.ts'
import { assertVisible, eventually } from '../assertions.ts'

test('repository admin configures protection and manages a matching tag', async (context) => {
  const forge = await signIn(webURL, 'admin', adminPassword)
  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  const headers = { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf }
  const repo = forge.baseURL + '/admin/tag-protection'
  const api = forge.baseURL + '/api/repos/admin/tag-protection'
  assert.equal((await request.post(forge.baseURL + '/api/repos', {
    headers, data: { name: 'tag-protection', is_private: true },
  })).status, 201)
  assert.equal((await request.post(api + '/init', { headers, data: {} })).status, 201)

  await page.goto(forge.baseURL + '/login')
  await page.getByRole('textbox').first().fill('admin')
  await page.locator('input[type="password"]').fill(adminPassword)
  await page.getByRole('button', { name: /^登录$|^Sign in$/i }).click()
  await eventually(() => assert.match(page.url(), /\/repos/))
  await page.goto(repo + '/settings')

  const rules = page.getByRole('region', { name: /^标签保护$|^Tag protection$/ })
  await rules.getByLabel(/标签名或通配模式|Tag name or wildcard/).fill('release/*')
  await rules.getByRole('button', { name: /^保存$|^Save$/ }).click()
  await assertVisible(rules.getByText('release/*', { exact: true }))
  await rules.getByRole('link', { name: /查看标签|View tags/ }).click()
  await eventually(() => assert.match(page.url(), /\/branches\?tab=tags/))

  const tag = 'release/v1'
  await page.getByLabel(/^标签名$|^Tag name$/).fill(tag)
  await page.getByRole('button', { name: /^创建标签$|^Create tag$/ }).click()
  await assertVisible(page.getByText(tag, { exact: true }))
  await assertVisible(page.getByText(/^受保护$|^Protected$/))

  await page.getByRole('button', { name: /^删除$|^Delete$/ }).click()
  const dialog = page.getByRole('alertdialog')
  const confirmed = dialog.getByRole('button', { name: /^确认$|^Confirm$/ })
  await eventually(async () => assert.equal(await confirmed.disabled(), true))
  await dialog.getByRole('textbox').fill(tag)
  await confirmed.click()
  await eventually(async () => assert.equal(await page.getByText(tag, { exact: true }).count(), 0))
  const protection = await request.get(api + '/tag-protections', { headers })
  const saved = protection.body
  assert.equal(saved.length, 1)
  assert.partialDeepStrictEqual(saved, [{ pattern: 'release/*' }])
})
