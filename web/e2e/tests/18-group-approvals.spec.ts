import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { request, signIn } from '../request.ts'

test('a subgroup inherits its parent’s merge approval floor', async () => {
  const { cookieJar, csrf } = await signIn(webURL, 'admin', adminPassword)
  const headers = { Cookie: cookieJar, 'X-CSRF-Token': csrf }
  const parent = 'approval-floor'
  const subgroup = parent + '/platform'
  await request.post(webURL + '/api/orgs', { headers, data: { name: parent } }).expect(201)
  await request.post(webURL + '/api/groups/subgroups', {
    headers, data: { parent_path: parent, name: 'platform' },
  }).expect(201)

  const approvals = webURL + '/api/groups/merge-approvals?path='
  const branch = 'main'
  await request.put(approvals + parent, { headers, data: { branch, required_approvals: 2 } }).expect(200)
  const child = approvals + encodeURIComponent(subgroup)
  for (const floor of [1, 0]) {
    const updated = await request.put(child, { headers, data: { branch, required_approvals: floor } }).expect(200)
    const rules = [{ group: parent, branch, required_approvals: 2 }]
    if (floor > 0) rules.push({ group: subgroup, branch, required_approvals: floor })
    assert.equal(updated.body.rules.length, rules.length)
    for (const rule of rules) {
      const saved = (updated.body.rules as { group: string }[]).find(item => item.group === rule.group)
      assert.partialDeepStrictEqual(saved, rule)
    }
  }
})
