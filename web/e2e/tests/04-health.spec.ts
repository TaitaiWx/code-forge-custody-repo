import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { request, signIn } from '../request.ts'

test('healthz returns 200 + ok', async () => {
  const r = await request.get(`${webURL}/healthz`)
  assert.equal(r.status, 200)
  assert.match(r.text, /^ok/)
})

test('readyz returns 200 with all checks ok', async () => {
  const r = await request.get(`${webURL}/readyz`)
  assert.equal(r.status, 200)
  const j = r.body
  assert.equal(j.status, 'ready')
  for (const check of Object.values(j.checks)) {
    assert.equal(check, 'ok')
  }
})

test('audit log records repo.create after API create', async () => {
  const forge = await signIn(webURL, 'admin', adminPassword)
  await request.post(`${forge.baseURL}/api/repos`, {
    headers: { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf, 'Content-Type': 'application/json' },
    data: { name: 'audit-test', is_private: false },
  })
  const r = await request.get(`${forge.baseURL}/api/admin/audit`, {
    headers: { Cookie: forge.cookieJar },
  })
  assert.ok(r.ok)
  const events: { action: string; target_name: string }[] = r.body
  const found = events.find((e) => e.action === 'repo.create' && e.target_name === 'admin/audit-test')
  assert.ok(found, 'repo.create event present in audit log')
})

test('site admin downloads filtered membership audit events', async () => {
  const forge = await signIn(webURL, 'admin', adminPassword)
  const headers = { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf }
  const org = await request.post(`${forge.baseURL}/api/orgs`, { headers, data: { name: 'audit-browser-team' } })
  assert.equal(org.status, 201)
  const user = await request.post(`${forge.baseURL}/api/admin/users`, {
    headers,
    data: { username: 'audit-browser-user', email: 'audit-browser@example.test', password: 'audit-test-password' },
  })
  assert.equal(user.status, 201)
  const members = `${forge.baseURL}/api/orgs/audit-browser-team/members`
  assert.equal((await request.post(members, { headers, data: { username: 'audit-browser-user', role: 'member' } })).status, 204)
  assert.equal((await request.delete(`${members}/audit-browser-user`, { headers })).status, 204)

  const csv = await request.get(forge.baseURL + '/api/admin/audit?format=csv&action=org.member.remove&target_type=org', { headers }).expect(200)
  assert.match(String(csv.headers['content-disposition']), /forged-audit-events\.csv/)
  assert.ok(csv.text.includes('org.member.remove,org,'))
  assert.ok(csv.text.includes('audit-browser-user'))
  assert.ok(!csv.text.includes('org.member.add'))
})
