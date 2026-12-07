import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { openBrowser } from '../browser.ts'
import { assertVisible, eventually } from '../assertions.ts'

test('the account page rejects an unavailable external identity link', async (context) => {
  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  await page.goto(webURL + '/login')
  await page.getByRole('textbox').first().fill('admin')
  await page.locator('input[type="password"]').fill(adminPassword)
  await page.getByRole('button', { name: /^登录$|^Sign in$/i }).click()
  await eventually(() => assert.match(page.url(), /\/repos/))

  const preview = page.waitForResponse((response) => response.url() === webURL + '/api/account/identities/preview')
  await page.goto(webURL + '/account#identity-link=unavailable')
  assert.equal((await preview).status(), 404)
  const settings = page.getByRole('region', { name: /^外部身份$|^External identities$/ })
  await assertVisible(settings.getByText('identity or link request is unavailable or expired'))
  assert.equal(await settings.getByRole('button', { name: /^确认$|^Confirm$/ }).count(), 0)
  await settings.getByRole('button', { name: /^取消$|^Cancel$/ }).click()
  await eventually(() => assert.match(page.url(), /\/account$/))
})
