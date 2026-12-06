import { test, expect } from './_fixture'

test('configure secret protection and scan history with redacted results', async ({ page, request, forge }) => {
  const headers = { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf }
  const repo = forge.baseURL + '/admin/secret-protection-ui'
  const api = forge.baseURL + '/api/repos/admin/secret-protection-ui'
  const marker = '-----BEGIN OPENSSH ' + 'PRIVATE KEY-----'
  const fixture = 'X'.repeat(48)
  expect((await request.post(forge.baseURL + '/api/repos', {
    headers, data: { name: 'secret-protection-ui', is_private: true },
  })).status()).toBe(201)
  expect((await request.post(api + '/init', {
    headers, data: { content: `${marker}\n${fixture}\n` },
  })).status()).toBe(201)

  await page.goto(forge.baseURL + '/login')
  await page.getByRole('textbox').first().fill('admin')
  await page.locator('input[type="password"]').fill('testpass1234')
  await page.getByRole('button', { name: /登录|Sign in/i }).click()
  await expect(page).toHaveURL(/\/repos/)
  await page.goto(repo + '/settings')
  const protection = page.getByRole('region', { name: /^密钥推送保护$|^Secret push protection$/ })
  const mode = protection.getByLabel(/保护模式|Protection mode/)
  await mode.selectOption('block')
  await protection.getByRole('button', { name: /^保存$|^Save$/ }).click()
  await expect(protection.getByRole('button', { name: /^保存$|^Save$/ })).toBeDisabled()

  await protection.getByRole('button', { name: /扫描历史|Scan history/ }).click()
  await expect(protection.getByRole('status')).toHaveText(/扫描完成，发现 1 个匹配对象|Scan complete. Found 1 matching objects/)
  await expect(protection.getByText('private-key', { exact: true }).first()).toBeVisible()
  await expect(protection.getByText(fixture)).toHaveCount(0)
  await page.reload()
  await expect(protection.getByRole('status')).toHaveText(/扫描完成，发现 1 个匹配对象|Scan complete. Found 1 matching objects/)
  const blocked = await request.put(api + '/files', {
    headers, data: { path: 'another.txt', content: `${marker}\n${'Y'.repeat(48)}\n`, message: 'Synthetic fixture' },
  })
  expect(blocked.status()).toBe(422)
  expect(await blocked.text()).not.toContain(marker)
})

test('group protection is inherited by subgroup repositories', async ({ page, request, forge }) => {
  const headers = { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf }
  const parent = 'protected-group-ui'
  const subgroup = `${parent}/engineering`
  const namespace = encodeURIComponent(subgroup)
  expect((await request.post(forge.baseURL + '/api/orgs', { headers, data: { name: parent } })).status()).toBe(201)
  expect((await request.post(forge.baseURL + '/api/groups/subgroups', {
    headers, data: { parent_path: parent, name: 'engineering' },
  })).status()).toBe(201)
  expect((await request.post(forge.baseURL + '/api/repos', {
    headers, data: { owner: subgroup, name: 'project', is_private: true },
  })).status()).toBe(201)

  await page.goto(forge.baseURL + '/login')
  await page.getByRole('textbox').first().fill('admin')
  await page.locator('input[type="password"]').fill('testpass1234')
  await page.getByRole('button', { name: /登录|Sign in/i }).click()
  await expect(page).toHaveURL(/\/repos/)
  await page.goto(forge.baseURL + '/orgs/' + parent)
  const group = page.getByRole('region', { name: /组织密钥推送保护|Group secret push protection/ })
  await group.getByLabel(/本组最低级别|Group minimum/).selectOption('block')
  await group.getByRole('button', { name: /^保存$|^Save$/ }).click()
  await expect(group.getByText(/当前生效：阻止|Effective mode: Block/)).toBeVisible()
  await group.getByRole('link', { name: subgroup }).click()
  await expect(group.getByText(/继承的最低级别：阻止|Inherited minimum: Block/)).toBeVisible()

  await page.goto(forge.baseURL + '/' + namespace + '/project/settings')
  const protection = page.getByRole('region', { name: /^密钥推送保护$|^Secret push protection$/ })
  await expect(protection.getByLabel(/保护模式|Protection mode/)).toHaveValue('disabled')
  await expect(protection.getByText(/当前生效：阻止|Effective mode: Block/)).toBeVisible()
})
