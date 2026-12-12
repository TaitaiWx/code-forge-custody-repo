import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { request, signIn } from '../request.ts'

test('unavailable external identity links cannot be previewed or confirmed', async () => {
  const { cookieJar, csrf } = await signIn(webURL, 'admin', adminPassword)
  const headers = { Cookie: cookieJar, 'X-CSRF-Token': csrf }
  const identities = webURL + '/api/account/identities'
  const data = { token: 'unavailable' }
  const preview = await request.post(identities + '/preview', { headers, data }).expect(404)
  assert.match(preview.text, /identity or link request is unavailable or expired/)
  await request.post(identities + '/confirm', { headers, data }).expect(404)
})
