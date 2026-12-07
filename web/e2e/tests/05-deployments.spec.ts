import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { openBrowser } from '../browser.ts'
import { request, signIn } from '../request.ts'
import { eventually } from '../assertions.ts'

// Deployment lifecycle with and without an approval gate.
//   1. create env (no approval gate) → deployment auto-runs
//   2. create env (approval gate) → deployment is pending → approve → in_progress → mark success
test('deployments lifecycle: auto + manual-approval', async () => {
  const forge = await signIn(webURL, 'admin', adminPassword)
  const headers = {
    Cookie: forge.cookieJar,
    'X-CSRF-Token': forge.csrf,
    'Content-Type': 'application/json',
  }
  // Set up a repo
  await request.post(`${forge.baseURL}/api/repos`, {
    headers, data: { name: 'deploys-e2e', is_private: false },
  })

  // Two envs
  await request.post(`${forge.baseURL}/api/repos/admin/deploys-e2e/environments`, {
    headers, data: { name: 'staging', require_approval: false },
  })
  await request.post(`${forge.baseURL}/api/repos/admin/deploys-e2e/environments`, {
    headers, data: { name: 'production', require_approval: true },
  })

  // Trigger staging — should land in 'in_progress' immediately
  let r = await request.post(
    `${forge.baseURL}/api/repos/admin/deploys-e2e/environments/staging/deployments`,
    { headers, data: { commit_sha: '0000000000000000000000000000000000000001', branch: 'main' } },
  )
  assert.ok(r.ok)
  let d = r.body as { state: string; id: number; approved_by_name?: string; log_url?: string }
  assert.equal(d.state, 'in_progress')

  // Trigger production — should be 'pending' (approval gate)
  r = await request.post(
    `${forge.baseURL}/api/repos/admin/deploys-e2e/environments/production/deployments`,
    { headers, data: { commit_sha: '0000000000000000000000000000000000000001', branch: 'main' } },
  )
  assert.ok(r.ok)
  d = r.body
  assert.equal(d.state, 'pending')
  const prodID = d.id

  // Approve → 'in_progress'
  r = await request.post(`${forge.baseURL}/api/repos/admin/deploys-e2e/deployments/${prodID}/approve`, { headers })
  assert.ok(r.ok)
  d = r.body
  assert.equal(d.state, 'in_progress')
  assert.equal(d.approved_by_name, 'admin')

  // Mark success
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
  // Wait for either env card or empty state
  await page.waitForNetworkIdle({ timeout: 5000 }).catch(() => {})
  const real = errors.filter((e) => !/401|404|Failed to load resource/i.test(e))
  assert.deepEqual(real, [], 'no react crashes')
})
