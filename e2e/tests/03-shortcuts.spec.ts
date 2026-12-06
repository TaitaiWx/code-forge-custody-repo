import type { Page } from '@playwright/test'
import { test, expect } from './_fixture'

async function login(page: Page, baseURL: string) {
  await page.goto(`${baseURL}/login`)
  await page.getByRole('textbox').first().fill('admin')
  await page.locator('input[type="password"]').fill('testpass1234')
  await page.getByRole('button', { name: /登录|Sign in/i }).click()
  await expect(page).toHaveURL(/\/repos/)
}

test('? opens cheatsheet, Esc closes', async ({ page, forge }) => {
  await login(page, forge.baseURL)
  await page.keyboard.press('?')
  await expect(page.getByRole('heading', { name: /快捷键|Keyboard shortcuts/ })).toBeVisible()
  await page.keyboard.press('Escape')
  await expect(page.getByRole('heading', { name: /快捷键|Keyboard shortcuts/ })).not.toBeVisible()
})

test('g r jumps to /repos, g d to /discover', async ({ page, forge }) => {
  await login(page, forge.baseURL)
  await page.goto(`${forge.baseURL}/account`)
  // Wait for SPA hydration so ShortcutCheatsheet's keydown listener is
  // actually attached AND there's no transient `<input autofocus>` left
  // over from the SPA's initial form render. Without this, Playwright
  // sometimes fires `g` before the listener is bound, and we just sit
  // staring at /account.
  await page.waitForLoadState('networkidle')
  await page.locator('body').click({ position: { x: 5, y: 5 } })
  await page.keyboard.press('g')
  await page.keyboard.press('r')
  await expect(page).toHaveURL(/\/repos/)
  await page.keyboard.press('g')
  await page.keyboard.press('d')
  await expect(page).toHaveURL(/\/discover/)
})
