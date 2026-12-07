import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { openBrowser } from '../browser.ts'
import { assertVisible, eventually } from '../assertions.ts'
import type { BrowserPage } from '../browser.ts'

async function login(page: BrowserPage, baseURL: string) {
  await page.goto(`${baseURL}/login`)
  await page.getByRole('textbox').first().fill('admin')
  await page.locator('input[type="password"]').fill(adminPassword)
  await page.getByRole('button', { name: /^登录$|^Sign in$/i }).click()
  await eventually(() => assert.match(page.url(), /\/repos/))
}

test('? opens cheatsheet, Esc closes', async (context) => {
  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  await login(page, webURL)
  await page.keyboard.press('?')
  await assertVisible(page.getByRole('heading', { name: /快捷键|Keyboard shortcuts/ }))
  await page.keyboard.press('Escape')
  await eventually(async () => assert.equal(await page.getByRole('heading', { name: /快捷键|Keyboard shortcuts/ }).visible(), false))
})

test('g r jumps to /repos, g d to /discover', async (context) => {
  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  await login(page, webURL)
  await page.goto(`${webURL}/account`)
  // Wait for SPA hydration so ShortcutCheatsheet's keydown listener is
  // actually attached AND there's no transient `<input autofocus>` left
  // over from the SPA's initial form render. Without this, Forge E2E
  // sometimes fires `g` before the listener is bound, and we just sit
  // staring at /account.
  await page.waitForNetworkIdle()
  await page.locator('body').click({ position: { x: 5, y: 5 } })
  await page.keyboard.press('g')
  await page.keyboard.press('r')
  await eventually(() => assert.match(page.url(), /\/repos/))
  await page.keyboard.press('g')
  await page.keyboard.press('d')
  await eventually(() => assert.match(page.url(), /\/discover/))
})
