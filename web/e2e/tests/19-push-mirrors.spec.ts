import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { openBrowser } from '../browser.ts'
import { request, signIn } from '../request.ts'
import { assertVisible, eventually } from '../assertions.ts'

test('repository settings save a paused mirror and mask its token', async (context) => {
  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  const origin = 'http://127.0.0.1:1'
  const forge = await signIn(webURL, 'admin', adminPassword)
  const headers = { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf }
  const base = forge.baseURL + '/api/repos'
  const token = 'synthetic-mirror-token'
  assert.equal((await request.post(base, { headers, data: { name: 'mirror-settings', is_private: true } })).status, 201)

  await page.goto(forge.baseURL + '/login')
  await page.getByRole('textbox').first().fill('admin')
  await page.locator('input[type="password"]').fill(adminPassword)
  await page.getByRole('button', { name: /^登录$|^Sign in$/i }).click()
  await eventually(() => assert.match(page.url(), /\/repos/))
  await page.goto(forge.baseURL + '/admin/mirror-settings/settings')

  const section = page.getByRole('region', { name: /^推送镜像$|^Push mirrors$/ })
  const url = origin + '/destination.git'
  await section.getByRole('button', { name: /添加镜像|Add mirror/ }).click()
  await section.getByLabel(/目标仓库 URL|Destination repository URL/).fill(url)
  await section.getByLabel(/远端用户名|Remote username/).fill('mirrorer')
  await section.getByLabel(/远端访问令牌|Remote access token/).fill(token)
  await section.getByLabel(/启用自动同步|Enable automatic synchronization/).uncheck()
  await section.getByRole('button', { name: /^保存$|^Save$/ }).click()
  await assertVisible(section.getByText(url, { exact: true }))
  await assertVisible(section.getByText(/^已暂停$|^Paused$/))
  await eventually(async () => assert.equal(await section.getByRole('button', { name: /立即同步|Sync now/ }).disabled(), true))

  const saved = await request.get(base + '/admin/mirror-settings/push-mirrors', { headers })
  assert.ok(!saved.text.includes(token))
  const payload = saved.body as { mirrors: unknown[] }
  assert.equal(payload.mirrors.length, 1)
  assert.partialDeepStrictEqual(payload, { mirrors: [{
    enabled: false, prune_deleted: false, overwrite_diverged: false, has_credential: true,
  }] })
  await section.getByRole('button', { name: /^编辑$|^Edit$/ }).click()
  await eventually(async () => assert.equal(await section.getByLabel(/远端访问令牌|Remote access token/).value(), ''))
  await section.getByRole('button', { name: /^取消$|^Cancel$/ }).click()
  await section.getByRole('button', { name: /移除镜像|Remove mirror/ }).click()
  await page.getByRole('alertdialog').getByRole('button', { name: /^确认$|^Confirm$/ }).click()
  await eventually(async () => assert.equal(await section.getByText(url, { exact: true }).count(), 0))

})
