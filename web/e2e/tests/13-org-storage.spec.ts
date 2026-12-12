import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { request, signIn } from '../request.ts'
import { assertVisible, eventually } from '../assertions.ts'

test('monthly organization usage is private and the current month stays open', async () => {
  const forge = await signIn(webURL, 'admin', adminPassword)
  const headers = { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf }
  const name = 'workspace-monthly-usage'
  const organization = await request.post(`${forge.baseURL}/api/orgs`, { headers, data: { name } })
  assert.equal(organization.status, 201)
  const month = new Date().toISOString().slice(0, 7)
  const base = `${forge.baseURL}/api/orgs/${name}/usage/monthly`
  const preview = await request.get(`${base}/${month}`, { headers })
  assert.equal(preview.status, 200)
  assert.partialDeepStrictEqual(preview.body, {
    month, finalized_at: null, storage_byte_days: '0',
    ci_local_run_ms: '0', ci_runner_run_ms: '0',
  })
  assert.equal((await request.get(`${base}/${month}`)).status, 401)
  assert.equal((await request.get(`${base}/2026-13`, { headers })).status, 400)
  assert.equal((await request.put(`${base}/${month}`, { headers })).status, 409)

  const other = await request.post(`${forge.baseURL}/api/admin/users`, {
    headers, data: { username: 'other-statement-user', email: 'other@example.test', password: 'statement-test-password' },
  })
  assert.equal(other.status, 201)
  const otherSession = await signIn(forge.baseURL, 'other-statement-user', 'statement-test-password')
  await request.get(`${base}/${month}`, { headers: { Cookie: otherSession.cookieJar } }).expect(403)
})

test('organization storage quotas and usage reports reflect saved data', async () => {
  const { cookieJar, csrf } = await signIn(webURL, 'admin', adminPassword)
  const headers = { Cookie: cookieJar, 'X-CSRF-Token': csrf }
  const name = 'workspace-storage'
  await request.post(webURL + '/api/orgs', { headers, data: { name } }).expect(201)

  const org = webURL + '/api/orgs/' + name
  const initial = await request.get(org + '/storage', { headers }).expect(200)
  assert.partialDeepStrictEqual(initial.body, { quota_bytes: 0, used_bytes: 0 })

  const quota_bytes = 1048576
  await request.put(org + '/storage', { headers, data: { quota_bytes } }).expect(204)
  const saved = await request.get(org + '/storage', { headers }).expect(200)
  assert.partialDeepStrictEqual(saved.body, { quota_bytes, git_bytes: 0, cache_bytes: 0, package_bytes: 0 })

  const now = new Date()
  const today = now.toISOString().slice(0, 10)
  now.setUTCDate(now.getUTCDate() + 1)
  const tomorrow = now.toISOString().slice(0, 10)
  const usage = org + '/usage?from=' + today + '&until=' + tomorrow
  const history = await request.get(usage, { headers }).expect(200)
  assert.partialDeepStrictEqual(history.body, { days: [{ date: today }] })
  const csv = await request.get(usage + '&format=csv', { headers }).expect(200)
  assert.ok(csv.text.includes('org_id,date_utc,storage_observed_at'))
  assert.equal(csv.text.trimEnd().split('\n').length, 2)
  assert.ok(csv.text.includes(today))

  const artifact = '/api/registry/maven/' + name + '/com/example/sample/1.0/sample.jar'
  await request.put(webURL + artifact, { headers, data: Buffer.from('sample') }).expect(201)
  const packages = await request.get(webURL + '/api/packages/' + name, { headers }).expect(200)
  assert.partialDeepStrictEqual(packages.body, [{ scope: 'com.example', name: 'sample' }])
})
