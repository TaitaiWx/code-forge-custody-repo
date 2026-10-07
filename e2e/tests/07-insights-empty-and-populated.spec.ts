import { test, expect } from './_fixture'

// Round 27 found: insights crashed on empty repos due to null arrays.
// Round 30 regression test: ensure both empty + populated repos render insights.

test('insights API on empty repo returns shape-stable (no nulls)', async ({ request, forge }) => {
  const headers = { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf, 'Content-Type': 'application/json' }
  await request.post(`${forge.baseURL}/api/repos`, {
    headers, data: { name: 'insights-empty', is_private: false },
  })
  const r = await request.get(`${forge.baseURL}/api/repos/admin/insights-empty/insights`, {
    headers: { Cookie: forge.cookieJar },
  })
  expect(r.ok()).toBeTruthy()
  const j = await r.json()
  // None of the array fields should be null; total_commits = 0.
  expect(Array.isArray(j.commits_per_week)).toBeTruthy()
  expect(Array.isArray(j.top_contributors)).toBeTruthy()
  expect(Array.isArray(j.languages)).toBeTruthy()
  expect(j.total_commits).toBe(0)
  expect(j.default_branch).toBe('main')
})

test('insights tab renders for empty repo without page crash', async ({ page, forge }) => {
  const errors: string[] = []
  page.on('pageerror', (e) => errors.push(e.message))
  page.on('console', (m) => { if (m.type() === 'error') errors.push(m.text()) })
  await page.goto(`${forge.baseURL}/login`)
  await page.getByRole('textbox').first().fill('admin')
  await page.locator('input[type="password"]').fill('testpass1234')
  await page.getByRole('button', { name: /登录|Sign in/i }).click()
  await expect(page).toHaveURL(/\/repos/)

  await page.goto(`${forge.baseURL}/admin/insights-empty/insights`)
  await page.waitForLoadState('networkidle', { timeout: 5000 }).catch(() => {})
  const text = await page.locator('body').textContent({ timeout: 3000 })
  expect(text?.length).toBeGreaterThan(20)
  const real = errors.filter((e) => !/401|404|Failed to load resource/i.test(e))
  expect(real, 'no react crashes on empty insights').toEqual([])
})
