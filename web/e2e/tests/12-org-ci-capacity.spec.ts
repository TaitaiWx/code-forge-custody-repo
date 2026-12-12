import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { openBrowser } from '../browser.ts'
import { request, signIn } from '../request.ts'
import { eventually } from '../assertions.ts'

test('site admin can change CI limits from the organization page', async (context) => {
  const forge = await signIn(webURL, 'admin', adminPassword)
  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  const created = await request.post(`${forge.baseURL}/api/orgs`, {
    headers: { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf },
    data: { name: 'ci-capacity-org' },
  })
  assert.ok(created.ok)

  await page.goto(`${forge.baseURL}/login`)
  await page.getByRole('textbox').first().fill('admin')
  await page.locator('input[type="password"]').fill(adminPassword)
  await page.getByRole('button', { name: /^登录$|^Sign in$/i }).click()
  await eventually(() => assert.match(page.url(), /\/repos/))

  await page.goto(`${forge.baseURL}/orgs/ci-capacity-org`)
  await page.getByRole('main').getByRole('link', { name: /^(设置|Settings)$/ }).click()
  const capacity = page.getByRole('region', { name: /CI 容量|CI capacity/ })
  const pipelineLimit = capacity.getByLabel(/流水线并发上限|Concurrent pipeline limit/)
  const runnerLimit = capacity.getByLabel(/Runner 作业并发上限|Concurrent Runner job limit/)
  await eventually(async () => assert.equal(await pipelineLimit.value(), '4'), 5000)
  await eventually(async () => assert.equal(await runnerLimit.value(), '16'))
  await pipelineLimit.fill('2')
  await runnerLimit.fill('5')
  const saved = page.waitForResponse((response) => response.request().method() === 'PUT' && response.url().endsWith('/ci-capacity'))
  await capacity.getByRole('button', { name: /^保存$|^Save$/ }).click()
  assert.equal((await saved).status(), 204)
  await page.reload()
  await eventually(async () => assert.equal(await pipelineLimit.value(), '2'))
  await eventually(async () => assert.equal(await runnerLimit.value(), '5'))
})
