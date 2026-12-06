import { expect, test } from './_fixture'

test('an external identity is displayed for confirmation before it is linked', async ({ page, forge }) => {
  const base = forge.baseURL
  const api = base + '/api/account/identities'
  await page.goto(base + '/login')
  await page.getByRole('textbox').first().fill('admin')
  await page.locator('input[type="password"]').fill('testpass1234')
  await page.getByRole('button', { name: /^登录$|^Sign in$/i }).click()
  await expect(page).toHaveURL(/\/repos/)

  let confirmations = 0
  await page.route(api, (route) => route.fulfill({ json: {
    identities: [], recent: true, totp_enabled: false,
    providers: [{ kind: 'oidc', name: 'directory', display_name: 'Test Directory' }],
  } }))
  await page.route(api + '/preview', (route) => route.fulfill({ json: {
    provider: 'Test Directory', email: 'external@example.test',
  } }))
  await page.route(api + '/confirm', (route) => {
    expect(route.request().postDataJSON()).toEqual({ token: 'fixture-proof' })
    confirmations++
    return route.fulfill({ status: 201, json: {
      id: 1, provider: 'oidc:directory', email: 'external@example.test', available: true,
    } })
  })

  await page.goto(base + '/account#identity-link=fixture-proof')
  const settings = page.getByRole('region', { name: /^外部身份$|^External identities$/ })
  await expect(settings.getByText(/确认绑定 Test Directory|Confirm link to Test Directory/)).toBeVisible()
  await expect(settings.getByText(/external@example\.test/)).toBeVisible()
  expect(confirmations).toBe(0)
  await settings.getByRole('button', { name: /^确认$|^Confirm$/ }).click()
  await expect(settings.getByRole('button', { name: /^解绑$|^Unlink$/ })).toBeVisible()
  await expect(page).toHaveURL(/\/account$/)
  expect(confirmations).toBe(1)
})
