import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { request, signIn } from '../request.ts'

test('an administrator can create and delete a tag matching a protection rule', async () => {
  const { cookieJar, csrf } = await signIn(webURL, 'admin', adminPassword)
  const headers = { Cookie: cookieJar, 'X-CSRF-Token': csrf }
  const api = webURL + '/api/repos/admin/tag-protection'
  await request.post(webURL + '/api/repos', { headers, data: { name: 'tag-protection', is_private: true } }).expect(201)
  await request.post(api + '/init', { headers, data: {} }).expect(201)

  const rule = { pattern: 'release/*', allowed_to_create: 'administrators' }
  await request.post(api + '/tag-protections', { headers, data: rule }).expect(201)
  const name = 'release/v1'
  const created = await request.post(api + '/tags', { headers, data: { name, target: 'main' } }).expect(201)
  assert.partialDeepStrictEqual(created.body, { name, protected: true, can_delete: true })
  const query = new URLSearchParams({ name, object_id: created.body.object_id })
  await request.delete(api + '/tags?' + query, { headers }).expect(204)

  const tags = await request.get(api + '/tags', { headers }).expect(200)
  assert.deepEqual(tags.body, [])
  const saved = await request.get(api + '/tag-protections', { headers }).expect(200)
  assert.partialDeepStrictEqual(saved.body, [rule])
})
