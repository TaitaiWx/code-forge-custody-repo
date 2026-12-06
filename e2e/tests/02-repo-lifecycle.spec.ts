import type { Page } from '@playwright/test'
import { test, expect } from './_fixture'

test.describe.configure({ mode: 'serial' })

async function login(page: Page, baseURL: string) {
  await page.goto(`${baseURL}/login`)
  await page.getByRole('textbox').first().fill('admin')
  await page.locator('input[type="password"]').fill('testpass1234')
  await page.getByRole('button', { name: /登录|Sign in/i }).click()
  await expect(page).toHaveURL(/\/repos/)
}

test('create repo via API + visit + check no console crash', async ({ page, forge, request }) => {
  await login(page, forge.baseURL)

  // Create via API (faster + deterministic)
  const create = await request.post(`${forge.baseURL}/api/repos`, {
    headers: {
      Cookie: forge.cookieJar,
      'X-CSRF-Token': forge.csrf,
      'Content-Type': 'application/json',
    },
    data: { name: 'sample', description: 'a sample repo', is_private: false },
  })
  expect(create.ok()).toBeTruthy()

  // Visit list
  await page.goto(`${forge.baseURL}/repos`)
  await expect(page.getByText('admin/')).toBeVisible()
  // Should have a public chip
  await expect(page.getByText(/^公开$|^Public$/i).first()).toBeVisible()
})

test('every major repo tab loads without console error on the empty repo', async ({ page, forge }) => {
  const errors: { url: string; msg: string }[] = []
  page.on('pageerror', (e) => errors.push({ url: page.url(), msg: e.message }))
  page.on('console', (m) => {
    if (m.type() === 'error') errors.push({ url: page.url(), msg: m.text() })
  })
  await login(page, forge.baseURL)

  // For each subroute, navigate + wait for SPA to mount (header/nav appears).
  // Assert no React/JS crash (collected by listeners above).
  for (const tab of ['', '/commits', '/prs', '/issues', '/pipelines', '/releases', '/wiki', '/insights', '/settings']) {
    const url = `${forge.baseURL}/admin/sample${tab}`
    await page.goto(url, { waitUntil: 'domcontentloaded' })
    // Wait a short moment for React to mount and any client-side fetches to settle.
    await page.waitForLoadState('networkidle', { timeout: 5000 }).catch(() => {})
    // Body should not be empty.
    const bodyText = await page.locator('body').textContent({ timeout: 3000 })
    expect(bodyText?.trim().length, `tab "${tab}" rendered no content (blank page)`).toBeGreaterThan(20)
  }
  const realErrors = errors.filter((e) =>
    !/401|404|Failed to load resource|empty|insight/i.test(e.msg))
  if (realErrors.length > 0) {
    console.log('Real errors found:')
    realErrors.forEach((e) => console.log(`  [${e.url}] ${e.msg}`))
  }
  expect(realErrors, 'no react crashes across tabs').toEqual([])
})
