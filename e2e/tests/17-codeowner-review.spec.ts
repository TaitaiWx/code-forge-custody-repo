import { test, expect } from './_fixture'

test('repository admin enables code owner approval for a protected branch', async ({ page, request, forge }) => {
  const headers = { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf }
  const repo = forge.baseURL + '/admin/codeowner-settings'
  const api = forge.baseURL + '/api/repos/admin/codeowner-settings'
  expect((await request.post(forge.baseURL + '/api/repos', {
    headers, data: { name: 'codeowner-settings', is_private: true },
  })).status()).toBe(201)
  expect((await request.post(api + '/init', { headers, data: {} })).status()).toBe(201)
  expect((await request.put(api + '/files', {
    headers, data: { branch: 'main', path: '.forge/CODEOWNERS', content: '* @admin\n', message: 'Record ownership' },
  })).status()).toBe(200)

  await page.goto(forge.baseURL + '/login')
  await page.getByRole('textbox').first().fill('admin')
  await page.locator('input[type="password"]').fill('testpass1234')
  await page.getByRole('button', { name: /登录|Sign in/i }).click()
  await expect(page).toHaveURL(/\/repos/)
  await page.goto(repo + '/settings')

  const section = page.getByRole('region', { name: 'Branch protection' })
  const requirement = section.getByRole('checkbox', { name: 'Require code owner approval' })
  await requirement.check()
  await expect(section.getByRole('checkbox', { name: 'Require pull request' })).toBeDisabled()
  await section.getByRole('button', { name: 'Add rule' }).click()
  await expect(section.getByText(/· code owner approval/)).toBeVisible()

  await section.getByRole('button', { name: 'Edit', exact: true }).click()
  await expect(requirement).toBeChecked()
  await expect(section.getByLabel('Branch pattern (glob)')).toBeDisabled()
  await requirement.uncheck()
  await section.getByRole('button', { name: 'Save rule' }).click()
  await expect.poll(async () => (await request.get(api + '/protections', { headers })).json()).toEqual([
    expect.objectContaining({ pattern: 'main', require_pr: true, require_codeowner_review: false }),
  ])
})
