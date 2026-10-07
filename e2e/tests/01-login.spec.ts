import { test, expect } from './_fixture'

test.describe.configure({ mode: 'serial' })

test('login page renders without console errors', async ({ page, forge }) => {
  const errors: string[] = []
  page.on('pageerror', (e) => errors.push(e.message))
  page.on('console', (m) => {
    if (m.type() === 'error') errors.push(m.text())
  })

  await page.goto(`${forge.baseURL}/login`)
  await expect(page.getByRole('button', { name: /登录|Sign in/i })).toBeVisible()

  // Whitelist the expected 401 from /api/auth/me before login
  const real = errors.filter((e) => !/401|Unauthorized|me:0/i.test(e))
  expect(real, 'no console pageerrors').toEqual([])
})

test('login flow: bad password rejects, good password lands on /repos', async ({ page, forge }) => {
  await page.goto(`${forge.baseURL}/login`)

  // Bad password
  await page.getByRole('textbox').first().fill('admin')
  await page.locator('input[type="password"]').fill('wrongpassword')
  await page.getByRole('button', { name: /登录|Sign in/i }).click()
  // Stays on /login
  await expect(page).toHaveURL(/\/login/)

  // Good password
  await page.locator('input[type="password"]').fill('testpass1234')
  await page.getByRole('button', { name: /登录|Sign in/i }).click()
  await expect(page).toHaveURL(/\/repos/)
})
