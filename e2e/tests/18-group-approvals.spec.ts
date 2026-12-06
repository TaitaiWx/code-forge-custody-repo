import { test, expect } from './_fixture'

test('a subgroup inherits its parent’s merge approval floor', async ({ page, request, forge }) => {
  const headers = { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf }
  const root = 'approval-floor-ui'
  const subgroup = `${root}/platform`
  const approvals = `${forge.baseURL}/api/groups/merge-approvals?path=${encodeURIComponent(subgroup)}`
  expect((await request.post(forge.baseURL + '/api/orgs', { headers, data: { name: root } })).status()).toBe(201)
  expect((await request.post(forge.baseURL + '/api/groups/subgroups', {
    headers, data: { parent_path: root, name: 'platform' },
  })).status()).toBe(201)

  await page.goto(forge.baseURL + '/login')
  await page.getByRole('textbox').first().fill('admin')
  await page.locator('input[type="password"]').fill('testpass1234')
  await page.getByRole('button', { name: /登录|Sign in/i }).click()
  await expect(page).toHaveURL(/\/repos/)
  await page.goto(forge.baseURL + '/orgs/' + root)
  const policy = page.getByRole('region', { name: /^组织合并审批$|^Group merge approvals$/ })
  await policy.getByLabel(/最低审批数|Minimum approvals/).fill('2')
  await policy.getByRole('button', { name: /^保存$|^Save$/ }).click()
  await expect(policy.getByText(/至少 2 人批准|2 approvals required/)).toBeVisible()

  await page.goto(forge.baseURL + '/orgs/' + encodeURIComponent(subgroup))
  await expect(policy.getByRole('link', { name: /继承自 approval-floor-ui|Inherited from approval-floor-ui/ })).toBeVisible()
  await policy.getByLabel(/最低审批数|Minimum approvals/).fill('1')
  await policy.getByRole('button', { name: /^保存$|^Save$/ }).click()
  await expect(policy.getByText(/至少 1 人批准|1 approvals required/)).toBeVisible()
  await policy.getByRole('button', { name: /^移除规则$|^Remove rule$/ }).click()
  await expect(policy.getByText(/至少 1 人批准|1 approvals required/)).toHaveCount(0)
  const saved = await (await request.get(approvals, { headers })).json() as { rules: { group: string; required_approvals: number }[] }
  expect(saved.rules).toEqual([expect.objectContaining({ group: root, required_approvals: 2 })])
})
