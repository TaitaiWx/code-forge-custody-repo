import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { openBrowser } from '../browser.ts'
import { request, signIn } from '../request.ts'
import { assertVisible, eventually } from '../assertions.ts'

test('a subgroup inherits its parent’s merge approval floor', async (context) => {
  const forge = await signIn(webURL, 'admin', adminPassword)
  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  const headers = { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf }
  const root = 'approval-floor-ui'
  const subgroup = `${root}/platform`
  const approvals = `${forge.baseURL}/api/groups/merge-approvals?path=${encodeURIComponent(subgroup)}`
  assert.equal((await request.post(forge.baseURL + '/api/orgs', { headers, data: { name: root } })).status, 201)
  assert.equal((await request.post(forge.baseURL + '/api/groups/subgroups', {
    headers, data: { parent_path: root, name: 'platform' },
  })).status, 201)

  await page.goto(forge.baseURL + '/login')
  await page.getByRole('textbox').first().fill('admin')
  await page.locator('input[type="password"]').fill(adminPassword)
  await page.getByRole('button', { name: /^登录$|^Sign in$/i }).click()
  await eventually(() => assert.match(page.url(), /\/repos/))
  await page.goto(forge.baseURL + '/orgs/' + root)
  const main = page.getByRole('main')
  const settings = main.getByRole('link', { name: /^(设置|Settings)$/ })
  const approvalsLink = main.getByRole('link', { name: /^(合并审批|Merge approvals)$/ })
  await settings.click()
  await approvalsLink.click()
  const policy = page.getByRole('region', { name: /^组织合并审批$|^Group merge approvals$/ })
  await policy.getByLabel(/最低审批数|Minimum approvals/).fill('2')
  await policy.getByRole('button', { name: /^保存$|^Save$/ }).click()
  await assertVisible(policy.getByText(/至少 2 人批准|2 approvals required/))

  await page.goto(forge.baseURL + '/orgs/' + encodeURIComponent(subgroup) + '?view=settings&section=approvals')
  const inherited = policy.getByRole('link', { name: /继承自 approval-floor-ui|Inherited from approval-floor-ui/ })
  await inherited.click()
  await eventually(() => assert.equal(new URL(page.url()).pathname, '/orgs/' + root))
  assert.equal(new URL(page.url()).searchParams.get('section'), 'approvals')
  await assertVisible(policy.getByText(/至少 2 人批准|2 approvals required/))
  await page.evaluate(() => history.back())
  await assertVisible(inherited)
  await policy.getByLabel(/最低审批数|Minimum approvals/).fill('1')
  await policy.getByRole('button', { name: /^保存$|^Save$/ }).click()
  await assertVisible(policy.getByText(/至少 1 人批准|1 approvals required/))
  await policy.getByRole('button', { name: /^移除规则$|^Remove rule$/ }).click()
  await eventually(async () => assert.equal(await policy.getByText(/至少 1 人批准|1 approvals required/).count(), 0))
  const saved = (await request.get(approvals, { headers })).body as { rules: { group: string; required_approvals: number }[] }
  assert.equal(saved.rules.length, 1)
  assert.partialDeepStrictEqual(saved.rules, [{ group: root, required_approvals: 2 }])
})
