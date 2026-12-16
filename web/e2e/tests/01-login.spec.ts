import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { openBrowser } from '../browser.ts'
import { assertVisible, eventually } from '../assertions.ts'

test('login rejects a bad password and signed-in users can open header menus after scrolling', async (context) => {
  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  await page.goto(`${webURL}/login`)

  await page.getByRole('textbox').first().fill('admin')
  await page.locator('input[type="password"]').fill('wrongpassword')
  await page.getByRole('button', { name: /^登录$|^Sign in$/i }).click()
  await eventually(() => assert.match(page.url(), /\/login/))

  await page.locator('input[type="password"]').fill(adminPassword)
  await page.getByRole('button', { name: /^登录$|^Sign in$/i }).click()
  await eventually(() => assert.match(page.url(), /\/repos/))
  await page.goto(`${webURL}/account`)
  await assertVisible(page.getByRole('tabpanel'))
  const scroll = await page.evaluate(() => {
    window.scrollTo({ top: 400, behavior: 'instant' })
    return window.scrollY
  })
  assert.ok(scroll > 0)
  for (const name of [/^admin$/, /^(新建|Create new)$/]) {
    await page.locator('header').getByRole('button', { name }).click()
    await assertVisible(page.getByRole('menu'))
    await eventually(async () => assert.ok(await page.evaluate(() => {
      const menu = document.querySelector('[role="menu"]')
      const header = document.querySelector('header')
      return menu?.checkVisibility() && menu.getBoundingClientRect().top >= 0 &&
        menu.getBoundingClientRect().top < innerHeight && header && header.getBoundingClientRect().bottom > 0
    })))
    assert.equal(await page.evaluate(() => window.scrollY), scroll)
    await page.keyboard.press('Escape')
    await eventually(async () => assert.equal(await page.getByRole('menu').count(), 0))
  }
})
