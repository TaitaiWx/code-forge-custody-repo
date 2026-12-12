import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { request, signIn } from '../request.ts'

test('insights API on empty repo returns shape-stable (no nulls)', async () => {
  const forge = await signIn(webURL, 'admin', adminPassword)
  const headers = { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf, 'Content-Type': 'application/json' }
  await request.post(`${forge.baseURL}/api/repos`, {
    headers, data: { name: 'insights-empty', is_private: false },
  })
  const r = await request.get(`${forge.baseURL}/api/repos/admin/insights-empty/insights`, {
    headers: { Cookie: forge.cookieJar },
  })
  assert.ok(r.ok)
  const j = r.body as Record<string, unknown>
  assert.ok(Array.isArray(j.commits_per_week))
  assert.ok(Array.isArray(j.top_contributors))
  assert.ok(Array.isArray(j.languages))
  assert.equal(j.total_commits, 0)
  assert.equal(j.default_branch, 'main')
})
