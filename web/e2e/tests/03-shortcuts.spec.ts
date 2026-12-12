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
  await page.getByRole('heading', { name: /^(仓库|Repositories)$/ }).click()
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
  // Click a rendered heading so the shortcuts run outside the account form.
  await page.getByRole('heading', { name: /^(账户设置|Account settings)$/ }).click()
  await page.keyboard.press('g')
  await page.keyboard.press('r')
  await eventually(() => assert.match(page.url(), /\/repos/))
  await page.keyboard.press('g')
  await page.keyboard.press('d')
  await eventually(() => assert.match(page.url(), /\/discover/))
})

test('developer credentials preserve the selected section across refresh and browser back', async (context) => {
  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  await login(page, webURL)
  await page.goto(webURL + '/settings/keys')
  await assertVisible(page.getByRole('heading', { name: /^SSH 密钥$|^SSH keys$/ }))
  await page.getByRole('radio', { name: /^个人访问令牌$|^Personal access tokens$/ }).click()
  await eventually(() => assert.equal(new URL(page.url()).searchParams.get('kind'), 'token'))
  await page.reload()
  await assertVisible(page.getByRole('button', { name: /^创建令牌$|^Create token$/ }))
  await page.getByRole('tab', { name: /^个人资料$|^Profile$/ }).click()
  await eventually(() => assert.equal(new URL(page.url()).searchParams.get('tab'), 'profile'))
  await page.evaluate(() => window.history.back())
  await assertVisible(page.getByRole('heading', { name: /^个人访问令牌$|^Personal access tokens$/ }))
})
