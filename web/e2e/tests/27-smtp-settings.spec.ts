import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { request, signIn } from '../request.ts'

test('only admins can change SMTP settings, secrets stay private and stale edits are rejected', async () => {
  const { cookieJar, csrf } = await signIn(webURL, 'admin', adminPassword)
  const headers = { Cookie: cookieJar, 'X-CSRF-Token': csrf }
  const endpoint = webURL + '/api/admin/smtp'
  await request.get(endpoint).expect(401)
  const username = 'reader-' + crypto.randomUUID().slice(0, 10)
  const readerPassword = crypto.randomUUID() + 'Az1!'
  await request.post(webURL + '/api/admin/users', {
    headers, data: { username, password: readerPassword, email: username + '@example.test' },
  }).expect(201)
  const reader = await signIn(webURL, username, readerPassword)
  const limited = { Cookie: reader.cookieJar, 'X-CSRF-Token': reader.csrf }
  await request.get(endpoint, { headers: limited }).expect(403)
  await request.put(endpoint, { headers: limited, data: {} }).expect(403)
  const initial = await request.get(endpoint, { headers }).expect(200)
  assert.equal(initial.body.enabled, false)
  const password = crypto.randomUUID()
  const save = (data: object) => request.put(endpoint, { headers, data })
  const data = { revision: initial.body.revision, enabled: false, base: webURL, host: 'smtp.example.test', port: 587,
    tls: false, username: 'sender', from: 'sender@example.test' }
  const result = await save({ ...data, password }).expect(200)
  assert.ok(!result.text.includes(password))
  const loaded = await request.get(endpoint, { headers }).expect(200)
  assert.equal(loaded.body.has_password, true)
  assert.ok(!loaded.text.includes(password))
  await save(data).expect(409)
  const updated = { ...data, revision: loaded.body.revision }
  await save({ ...updated, host: 'other.example.test' }).expect(400)
  await save({ ...updated, base: 'file:///other' }).expect(400)
  const kept = await save(updated).expect(200)
  assert.equal(kept.body.has_password, true)
  const cleared = await save({ ...updated, revision: kept.body.revision, username: '', host: '', from: '' }).expect(200)
  assert.equal(cleared.body.has_password, false)
})
