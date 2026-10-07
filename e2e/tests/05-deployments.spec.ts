import { test, expect } from './_fixture'

test.describe.configure({ mode: 'serial' })

// Round 30 + R29: end-to-end deployment lifecycle via API.
//   1. create env (no approval gate) → deployment auto-runs
//   2. create env (approval gate) → deployment is pending → approve → in_progress → mark success
test('deployments lifecycle: auto + manual-approval', async ({ request, forge }) => {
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
  expect(r.ok()).toBeTruthy()
  let d = await r.json()
  expect(d.state).toBe('in_progress')

  // Trigger production — should be 'pending' (approval gate)
  r = await request.post(
    `${forge.baseURL}/api/repos/admin/deploys-e2e/environments/production/deployments`,
    { headers, data: { commit_sha: '0000000000000000000000000000000000000001', branch: 'main' } },
  )
  expect(r.ok()).toBeTruthy()
  d = await r.json()
  expect(d.state).toBe('pending')
  const prodID = d.id

  // Approve → 'in_progress'
  r = await request.post(`${forge.baseURL}/api/repos/admin/deploys-e2e/deployments/${prodID}/approve`, { headers })
  expect(r.ok()).toBeTruthy()
  d = await r.json()
  expect(d.state).toBe('in_progress')
  expect(d.approved_by_name).toBe('admin')

  // Mark success
  r = await request.patch(`${forge.baseURL}/api/repos/admin/deploys-e2e/deployments/${prodID}`, {
    headers, data: { state: 'success', log_url: 'https://logs.example.com/abc' },
  })
  expect(r.ok()).toBeTruthy()
  d = await r.json()
  expect(d.state).toBe('success')
  expect(d.log_url).toBe('https://logs.example.com/abc')
})

test('deployments tab renders without console error', async ({ page, forge }) => {
  const errors: string[] = []
  page.on('pageerror', (e) => errors.push(e.message))
  page.on('console', (m) => { if (m.type() === 'error') errors.push(m.text()) })

  await page.goto(`${forge.baseURL}/login`)
  await page.getByRole('textbox').first().fill('admin')
  await page.locator('input[type="password"]').fill('testpass1234')
  await page.getByRole('button', { name: /登录|Sign in/i }).click()
  await expect(page).toHaveURL(/\/repos/)

  await page.goto(`${forge.baseURL}/admin/deploys-e2e/deployments`)
  // Wait for either env card or empty state
  await page.waitForLoadState('networkidle', { timeout: 5000 }).catch(() => {})
  const real = errors.filter((e) => !/401|404|Failed to load resource/i.test(e))
  expect(real, 'no react crashes').toEqual([])
})
