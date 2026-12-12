import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { openBrowser } from '../browser.ts'
import { request, signIn } from '../request.ts'
import { assertVisible, eventually } from '../assertions.ts'

test('repository admin enables code owner approval for a protected branch', async (context) => {
  const forge = await signIn(webURL, 'admin', adminPassword)
  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  const headers = { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf }
  const repo = forge.baseURL + '/admin/codeowner-settings'
  const api = forge.baseURL + '/api/repos/admin/codeowner-settings'
  assert.equal((await request.post(forge.baseURL + '/api/repos', {
    headers, data: { name: 'codeowner-settings', is_private: true },
  })).status, 201)
  assert.equal((await request.post(api + '/init', { headers, data: {} })).status, 201)
  assert.equal((await request.put(api + '/files', {
    headers, data: { branch: 'main', path: '.forge/CODEOWNERS', content: '* @admin\n', message: 'Record ownership' },
  })).status, 200)

  await page.goto(forge.baseURL + '/login')
  await page.getByRole('textbox').first().fill('admin')
  await page.locator('input[type="password"]').fill(adminPassword)
  await page.getByRole('button', { name: /^登录$|^Sign in$/i }).click()
  await eventually(() => assert.match(page.url(), /\/repos/))
  await page.goto(repo + '/settings')

  const section = page.getByRole('region', { name: /^(分支保护|Branch protection)$/ })
  const requirement = section.getByRole('checkbox', { name: /^(需要代码所有者审批|Require code owner approval)$/ })
  await requirement.check()
  await eventually(async () => assert.equal(await section.getByRole('checkbox', { name: /^(必须通过合并请求|Require pull request)$/ }).disabled(), true))
  await section.getByRole('button', { name: /^(添加规则|Add rule)$/ }).click()
  await assertVisible(section.getByText(/· (代码所有者审批|code owner approval)/))

  await section.getByRole('button', { name: /^(编辑|Edit)$/ }).click()
  await eventually(async () => assert.equal(await requirement.checked(), true))
  await eventually(async () => assert.equal(await section.getByLabel(/^(分支匹配模式|Branch pattern \(glob\))$/).disabled(), true))
  await requirement.uncheck()
  await section.getByRole('button', { name: /^(保存规则|Save rule)$/ }).click()
  await eventually(async () => {
    const response = await request.get(api + '/protections', { headers })
    const rules = response.body
    assert.equal(rules.length, 1)
    assert.partialDeepStrictEqual(rules, [{ pattern: 'main', require_pr: true, require_codeowner_review: false }])
  })
})
