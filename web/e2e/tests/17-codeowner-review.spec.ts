import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { request, signIn } from '../request.ts'

test('a protected branch saves and updates its code owner approval requirement', async () => {
  const { cookieJar, csrf } = await signIn(webURL, 'admin', adminPassword)
  const headers = { Cookie: cookieJar, 'X-CSRF-Token': csrf }
  const api = webURL + '/api/repos/admin/codeowner-settings'
  await request.post(webURL + '/api/repos', { headers, data: { name: 'codeowner-settings', is_private: true } }).expect(201)
  await request.post(api + '/init', { headers, data: {} }).expect(201)
  await request.put(api + '/files', {
    headers, data: { branch: 'main', path: '.forge/CODEOWNERS', content: '* @admin\n', message: 'Record ownership' },
  }).expect(200)

  for (const required of [true, false]) {
    const rule = { pattern: 'main', require_pr: true, require_codeowner_review: required }
    await request.post(api + '/protections', { headers, data: rule }).expect(201)
    const saved = await request.get(api + '/protections', { headers }).expect(200)
    assert.equal(saved.body.length, 1)
    assert.partialDeepStrictEqual(saved.body, [rule])
  }
})
