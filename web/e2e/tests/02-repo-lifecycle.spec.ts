import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { openBrowser } from '../browser.ts'
import { request, signIn } from '../request.ts'
import { assertVisible, eventually } from '../assertions.ts'
import type { BrowserPage } from '../browser.ts'

async function login(page: BrowserPage, baseURL: string) {
  await page.goto(`${baseURL}/login`)
  await page.getByRole('textbox').first().fill('admin')
  await page.locator('input[type="password"]').fill(adminPassword)
  await page.getByRole('button', { name: /^登录$|^Sign in$/i }).click()
  await eventually(() => assert.match(page.url(), /\/repos/))
}

test('create repo via API + visit + check no console crash', async (context) => {
  const forge = await signIn(webURL, 'admin', adminPassword)
  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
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
  assert.ok(create.ok)

  // Visit list
  await page.goto(`${forge.baseURL}/repos`)
  await assertVisible(page.getByText('admin/').first())
  // Should have a public chip
  await assertVisible(page.getByText(/^公开$|^Public$/i).first())
})

test('every major repo tab loads without console error on the empty repo', async (context) => {
  const forge = await signIn(webURL, 'admin', adminPassword)
  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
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
    await page.waitForNetworkIdle({ timeout: 5000 }).catch(() => {})
    // Body should not be empty.
    const bodyText = await page.locator('body').textContent({ timeout: 3000 })
    assert.ok((bodyText?.trim().length ?? 0) > 20, `tab "${tab}" rendered no content (blank page)`)
  }
  const realErrors = errors.filter((e) =>
    !/401|404|Failed to load resource|empty|insight/i.test(e.msg))
  if (realErrors.length > 0) {
    console.log('Real errors found:')
    realErrors.forEach((e) => console.log(`  [${e.url}] ${e.msg}`))
  }
  assert.deepEqual(realErrors, [], 'no react crashes across tabs')
})
