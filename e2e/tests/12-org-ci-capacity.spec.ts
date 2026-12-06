import { test, expect } from './_fixture'

test('site admin can change CI limits from the organization page', async ({ page, request, forge }) => {
  const created = await request.post(`${forge.baseURL}/api/orgs`, {
    headers: { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf },
    data: { name: 'ci-capacity-org' },
  })
  expect(created.ok()).toBeTruthy()

  await page.goto(`${forge.baseURL}/login`)
  await page.getByRole('textbox').first().fill('admin')
  await page.locator('input[type="password"]').fill('testpass1234')
  await page.getByRole('button', { name: /登录|Sign in/i }).click()
  await expect(page).toHaveURL(/\/repos/)

  await page.goto(`${forge.baseURL}/orgs/ci-capacity-org`)
  const capacity = page.getByRole('region', { name: /CI 容量|CI capacity/ })
  const pipelineLimit = capacity.getByLabel(/流水线并发上限|Concurrent pipeline limit/)
  const runnerLimit = capacity.getByLabel(/Runner 作业并发上限|Concurrent Runner job limit/)
  await expect(pipelineLimit).toHaveValue('4', { timeout: 5000 })
  await expect(runnerLimit).toHaveValue('16')
  await pipelineLimit.fill('2')
  await runnerLimit.fill('5')
  const saved = page.waitForResponse((response) => response.request().method() === 'PUT' && response.url().endsWith('/ci-capacity'))
  await capacity.getByRole('button', { name: /^保存$|^Save$/ }).click()
  expect((await saved).status()).toBe(204)
  await page.reload()
  await expect(pipelineLimit).toHaveValue('2')
  await expect(runnerLimit).toHaveValue('5')
})
