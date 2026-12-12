import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { openBrowser } from '../browser.ts'
import { request, signIn } from '../request.ts'
import { assertVisible, eventually } from '../assertions.ts'

test('deployments lifecycle: auto + manual-approval', async () => {
  const forge = await signIn(webURL, 'admin', adminPassword)
  const headers = {
    Cookie: forge.cookieJar,
    'X-CSRF-Token': forge.csrf,
    'Content-Type': 'application/json',
  }
  await request.post(`${forge.baseURL}/api/repos`, {
    headers, data: { name: 'deploys-e2e', is_private: false },
  })

  await request.post(`${forge.baseURL}/api/repos/admin/deploys-e2e/environments`, {
    headers, data: { name: 'staging', require_approval: false },
  })
  await request.post(`${forge.baseURL}/api/repos/admin/deploys-e2e/environments`, {
    headers, data: { name: 'production', require_approval: true },
  })

  let r = await request.post(
    `${forge.baseURL}/api/repos/admin/deploys-e2e/environments/staging/deployments`,
    { headers, data: { commit_sha: '0000000000000000000000000000000000000001', branch: 'main' } },
  )
  assert.ok(r.ok)
  let d = r.body as { state: string; id: number; approved_by_name?: string; log_url?: string }
  assert.equal(d.state, 'in_progress')

  r = await request.post(
    `${forge.baseURL}/api/repos/admin/deploys-e2e/environments/production/deployments`,
    { headers, data: { commit_sha: '0000000000000000000000000000000000000001', branch: 'main' } },
  )
  assert.ok(r.ok)
  d = r.body
  assert.equal(d.state, 'pending')
  const prodID = d.id

  r = await request.post(`${forge.baseURL}/api/repos/admin/deploys-e2e/deployments/${prodID}/approve`, { headers })
  assert.ok(r.ok)
  d = r.body
  assert.equal(d.state, 'in_progress')
  assert.equal(d.approved_by_name, 'admin')

  r = await request.patch(`${forge.baseURL}/api/repos/admin/deploys-e2e/deployments/${prodID}`, {
    headers, data: { state: 'success', log_url: 'https://logs.example.com/abc' },
  })
  assert.ok(r.ok)
  d = r.body
  assert.equal(d.state, 'success')
  assert.equal(d.log_url, 'https://logs.example.com/abc')
})

test('deployments tab renders without console error', async (context) => {
  const forge = await signIn(webURL, 'admin', adminPassword)
  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  const errors: string[] = []
  page.on('pageerror', (e) => errors.push(e.message))
  page.on('console', (m) => { if (m.type() === 'error') errors.push(m.text()) })

  await page.goto(`${forge.baseURL}/login`)
  await page.getByRole('textbox').first().fill('admin')
  await page.locator('input[type="password"]').fill(adminPassword)
  await page.getByRole('button', { name: /^登录$|^Sign in$/i }).click()
  await eventually(() => assert.match(page.url(), /\/repos/))

  await page.goto(`${forge.baseURL}/admin/deploys-e2e/deployments`)
  await page.waitForNetworkIdle({ timeout: 5000 }).catch(() => {})
  const real = errors.filter((e) => !/401|404|Failed to load resource/i.test(e))
  assert.deepEqual(real, [], 'no react crashes')
})

test('an admin configures the first environment inline and edits it in place', async (context) => {
  const forge = await signIn(webURL, 'admin', adminPassword)
  const headers = { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf }
  const name = 'environment-' + crypto.randomUUID().slice(0, 8)
  await request.post(webURL + '/api/repos', { headers, data: { name, is_private: true } }).expect(201)
  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  await page.context().addCookies(forge.cookieJar.split('; ').map(pair => {
    const split = pair.indexOf('=')
    return { name: pair.slice(0, split), value: pair.slice(split + 1), url: webURL }
  }))
  const destination = webURL + '/admin/' + name + '/deployments'
  await page.goto(destination)
  const form = page.getByRole('form', { name: /^(新建环境|New environment)$/ })
  await assertVisible(form)
  const environment = '华东预发'
  await form.getByRole('textbox', { name: /环境名称|Environment name/ }).fill(environment)
  await form.getByRole('checkbox').check()
  await form.getByRole('button', { name: /^(创建环境|Create environment)$/ }).click()
  await assertVisible(page.getByText(environment, { exact: true }))
  await page.getByRole('button', { name: /^(编辑|Edit)$/ }).click()
  const edit = page.getByRole('form', { name: /^(编辑环境|Edit environment)$/ })
  const description = 'Internal preview environment'
  await edit.getByRole('textbox', { name: /说明|Description/ }).fill(description)
  await edit.getByRole('button', { name: /^(保存|Save)$/ }).click()
  await assertVisible(page.getByText(description, { exact: true }))
  await page.goto(destination)
  await assertVisible(page.getByText(description, { exact: true }))
  const result = await request.get(webURL + '/api/repos/admin/' + name + '/environments', { headers }).expect(200)
  assert.partialDeepStrictEqual(result.body, [{ environment: { name: environment, description, require_approval: true } }])

  const api = webURL + '/api/repos/admin/' + name
  await request.post(api + '/init', { headers, data: { content: '# Deployment verification' } }).expect(201)
  const commits = await request.get(api + '/commits', { headers }).expect(200)
  const sha = commits.body[0].Hash as string
  await request.post(api + '/environments/' + encodeURIComponent(environment) + '/deployments', {
    headers, data: { commit_sha: sha, branch: 'main' },
  }).expect(201)
  await page.goto(destination)
  await assertVisible(page.getByText(/^(等待审批|Awaiting approval)$/i).first())
  await page.getByRole('button', { name: /^(批准|Approve)$/ }).click()
  await assertVisible(page.getByText(/^(admin 已批准|Approved by admin)$/i))
  await assertVisible(page.getByRole('link', { name: sha.slice(0, 8) }).first())
})
