import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { openBrowser } from '../browser.ts'
import { request, signIn } from '../request.ts'
import { assertVisible, eventually } from '../assertions.ts'

test('configure secret protection and scan history with redacted results', async (context) => {
  const forge = await signIn(webURL, 'admin', adminPassword)
  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  const headers = { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf }
  const repo = forge.baseURL + '/admin/secret-protection-ui'
  const api = forge.baseURL + '/api/repos/admin/secret-protection-ui'
  const marker = '-----BEGIN OPENSSH ' + 'PRIVATE KEY-----'
  const secretSample = 'X'.repeat(48)
  assert.equal((await request.post(forge.baseURL + '/api/repos', {
    headers, data: { name: 'secret-protection-ui', is_private: true },
  })).status, 201)
  assert.equal((await request.post(api + '/init', {
    headers, data: { content: `${marker}\n${secretSample}\n` },
  })).status, 201)

  await page.goto(forge.baseURL + '/login')
  await page.getByRole('textbox').first().fill('admin')
  await page.locator('input[type="password"]').fill(adminPassword)
  await page.getByRole('button', { name: /^登录$|^Sign in$/i }).click()
  await eventually(() => assert.match(page.url(), /\/repos/))
  await page.goto(repo + '/settings')
  const protection = page.getByRole('region', { name: /^密钥推送保护$|^Secret push protection$/ })
  const mode = protection.getByLabel(/保护模式|Protection mode/)
  await mode.selectOption('block')
  await protection.getByRole('button', { name: /^保存$|^Save$/ }).click()
  await eventually(async () => assert.equal(await protection.getByRole('button', { name: /^保存$|^Save$/ }).disabled(), true))

  await protection.getByRole('button', { name: /扫描历史|Scan history/ }).click()
  await eventually(async () => assert.match(await protection.getByRole('status').text() ?? '', /扫描完成，发现 1 个匹配对象|Scan complete. Found 1 matching objects/))
  await assertVisible(protection.getByText('private-key', { exact: true }).first())
  await eventually(async () => assert.equal(await protection.getByText(secretSample).count(), 0))
  await page.reload()
  await eventually(async () => assert.match(await protection.getByRole('status').text() ?? '', /扫描完成，发现 1 个匹配对象|Scan complete. Found 1 matching objects/))
  const blocked = await request.put(api + '/files', {
    headers, data: { path: 'another.txt', content: `${marker}\n${'Y'.repeat(48)}\n`, message: 'Synthetic secret sample' },
  })
  assert.equal(blocked.status, 422)
  assert.ok(!blocked.text.includes(marker))
})

test('group protection is inherited by subgroup repositories', async (context) => {
  const forge = await signIn(webURL, 'admin', adminPassword)
  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  const headers = { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf }
  const parent = 'protected-group-ui'
  const subgroup = `${parent}/engineering`
  const namespace = encodeURIComponent(subgroup)
  assert.equal((await request.post(forge.baseURL + '/api/orgs', { headers, data: { name: parent } })).status, 201)
  assert.equal((await request.post(forge.baseURL + '/api/groups/subgroups', {
    headers, data: { parent_path: parent, name: 'engineering' },
  })).status, 201)
  assert.equal((await request.post(forge.baseURL + '/api/repos', {
    headers, data: { owner: subgroup, name: 'project', is_private: true },
  })).status, 201)

  await page.goto(forge.baseURL + '/login')
  await page.getByRole('textbox').first().fill('admin')
  await page.locator('input[type="password"]').fill(adminPassword)
  await page.getByRole('button', { name: /^登录$|^Sign in$/i }).click()
  await eventually(() => assert.match(page.url(), /\/repos/))
  await page.goto(forge.baseURL + '/orgs/' + parent)
  const main = page.getByRole('main')
  await main.getByRole('link', { name: /^(设置|Settings)$/ }).click()
  await main.getByRole('link', { name: /^(密钥保护|Secret protection)$/ }).click()
  const group = page.getByRole('region', { name: /组织密钥推送保护|Group secret push protection/ })
  await group.getByLabel(/本组最低级别|Group minimum/).selectOption('block')
  await group.getByRole('button', { name: /^保存$|^Save$/ }).click()
  await assertVisible(group.getByText(/当前生效：阻止|Effective mode: Block/))
  await group.getByRole('link', { name: subgroup }).click()
  await eventually(() => assert.equal(new URL(page.url()).searchParams.get('section'), 'secrets'))
  await assertVisible(group.getByText(/继承的最低级别：阻止|Inherited minimum: Block/))

  await page.goto(forge.baseURL + '/' + namespace + '/project/settings')
  const protection = page.getByRole('region', { name: /^密钥推送保护$|^Secret push protection$/ })
  await eventually(async () => assert.match(await protection.getByLabel(/保护模式|Protection mode/).text() ?? '', /停用|Disabled/))
  await assertVisible(protection.getByText(/当前生效：阻止|Effective mode: Block/))
})
