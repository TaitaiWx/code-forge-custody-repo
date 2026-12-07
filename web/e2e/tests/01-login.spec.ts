import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { openBrowser } from '../browser.ts'
import { assertVisible, eventually } from '../assertions.ts'

test('login page renders without console errors', async (context) => {
  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  const errors: string[] = []
  page.on('pageerror', (e) => errors.push(e.message))
  page.on('console', (m) => {
    if (m.type() === 'error') errors.push(m.text())
  })

  await page.goto(`${webURL}/login`)
  await assertVisible(page.getByRole('button', { name: /^登录$|^Sign in$/i }))

  // Whitelist the expected 401 from /api/auth/me before login
  const real = errors.filter((e) => !/401|Unauthorized|me:0/i.test(e))
  assert.deepEqual(real, [], 'no console pageerrors')
})

test('login flow: bad password rejects, good password lands on /repos', async (context) => {
  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  await page.goto(`${webURL}/login`)

  // Bad password
  await page.getByRole('textbox').first().fill('admin')
  await page.locator('input[type="password"]').fill('wrongpassword')
  await page.getByRole('button', { name: /^登录$|^Sign in$/i }).click()
  // Stays on /login
  await eventually(() => assert.match(page.url(), /\/login/))

  // Good password
  await page.locator('input[type="password"]').fill(adminPassword)
  await page.getByRole('button', { name: /^登录$|^Sign in$/i }).click()
  await eventually(() => assert.match(page.url(), /\/repos/))
})
