import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { openBrowser } from '../browser.ts'
import { request, signIn } from '../request.ts'
import { eventually } from '../assertions.ts'

// Verify that insights render for both empty and populated repositories.

test('insights API on empty repo returns shape-stable (no nulls)', async () => {
  const forge = await signIn(webURL, 'admin', adminPassword)
  const headers = { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf, 'Content-Type': 'application/json' }
  await request.post(`${forge.baseURL}/api/repos`, {
    headers, data: { name: 'insights-empty', is_private: false },
  })
  const r = await request.get(`${forge.baseURL}/api/repos/admin/insights-empty/insights`, {
    headers: { Cookie: forge.cookieJar },
  })
  assert.ok(r.ok)
  const j = r.body as Record<string, unknown>
  // None of the array fields should be null; total_commits = 0.
  assert.ok(Array.isArray(j.commits_per_week))
  assert.ok(Array.isArray(j.top_contributors))
  assert.ok(Array.isArray(j.languages))
  assert.equal(j.total_commits, 0)
  assert.equal(j.default_branch, 'main')
})

test('insights tab renders for empty repo without page crash', async (context) => {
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

  await page.goto(`${forge.baseURL}/admin/insights-empty/insights`)
  await page.waitForNetworkIdle({ timeout: 5000 }).catch(() => {})
  const text = await page.locator('body').textContent({ timeout: 3000 })
  assert.ok((text?.length ?? 0) > 20)
  const real = errors.filter((e) => !/401|404|Failed to load resource/i.test(e))
  assert.deepEqual(real, [], 'no react crashes on empty insights')
})
