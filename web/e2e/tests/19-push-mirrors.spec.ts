import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { request, signIn } from '../request.ts'

test('a paused push mirror keeps its token private and cannot synchronize', async () => {
  const { cookieJar, csrf } = await signIn(webURL, 'admin', adminPassword)
  const headers = { Cookie: cookieJar, 'X-CSRF-Token': csrf }
  const repos = webURL + '/api/repos'
  await request.post(repos, { headers, data: { name: 'mirror-settings', is_private: true } }).expect(201)

  const mirrors = repos + '/admin/mirror-settings/push-mirrors'
  const url = 'http://127.0.0.1:1/destination.git'
  const token = 'synthetic-mirror-token'
  const created = await request.post(mirrors, {
    headers, data: { url, username: 'mirrorer', token, enabled: false },
  }).expect(201)
  assert.ok(!created.text.includes(token))
  const saved = await request.get(mirrors, { headers }).expect(200)
  assert.ok(!saved.text.includes(token))
  assert.partialDeepStrictEqual(saved.body, { mirrors: [{
    url, enabled: false, prune_deleted: false, overwrite_diverged: false, has_credential: true,
  }] })

  const mirror = mirrors + '/' + created.body.id
  await request.post(mirror + '/sync', { headers }).expect(409)
  await request.delete(mirror, { headers }).expect(204)
  assert.deepEqual((await request.get(mirrors, { headers }).expect(200)).body.mirrors, [])
})
