import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { request, signIn } from '../request.ts'
import { eventually } from '../assertions.ts'

test('secret protection redacts history scans and rejects a new secret', async () => {
  const { cookieJar, csrf } = await signIn(webURL, 'admin', adminPassword)
  const headers = { Cookie: cookieJar, 'X-CSRF-Token': csrf }
  const name = 'secret-protection-check'
  const repo = webURL + '/api/repos/admin/' + name
  const marker = '-----BEGIN OPENSSH ' + 'PRIVATE KEY-----'
  const sample = 'X'.repeat(48)
  await request.post(webURL + '/api/repos', { headers, data: { name, is_private: true } }).expect(201)
  await request.post(repo + '/init', { headers, data: { content: `${marker}\n${sample}\n` } }).expect(201)

  const protection = repo + '/secret-protection'
  const saved = await request.put(protection, { headers, data: { mode: 'block' } }).expect(200)
  assert.partialDeepStrictEqual(saved.body, { mode: 'block', effective_mode: 'block' })
  const scan = protection + '/scan'
  await request.post(scan + '?background=1', { headers }).expect(202)
  await eventually(async () => {
    const result = await request.get(scan, { headers }).expect(200)
    assert.partialDeepStrictEqual(result.body, {
      status: 'complete', finding_count: 1, findings: [{ rule: 'private-key' }],
    })
    assert.ok(!result.text.includes(sample))
    assert.ok(!result.text.includes(marker))
  })

  const replacement = 'Y'.repeat(48)
  const blocked = await request.put(repo + '/files', {
    headers, data: { path: 'another.txt', content: `${marker}\n${replacement}\n`, message: 'Synthetic secret sample' },
  }).expect(422)
  assert.ok(!blocked.text.includes(marker))
  assert.ok(!blocked.text.includes(replacement))
})

test('group secret protection is inherited by subgroup repositories', async () => {
  const { cookieJar, csrf } = await signIn(webURL, 'admin', adminPassword)
  const headers = { Cookie: cookieJar, 'X-CSRF-Token': csrf }
  const parent = 'protected-group'
  const child = parent + '/engineering'
  await request.post(webURL + '/api/orgs', { headers, data: { name: parent } }).expect(201)
  await request.post(webURL + '/api/groups/subgroups', {
    headers, data: { parent_path: parent, name: 'engineering' },
  }).expect(201)
  await request.post(webURL + '/api/repos', {
    headers, data: { owner: child, name: 'project', is_private: true },
  }).expect(201)

  const groups = webURL + '/api/groups/secret-protection?path='
  await request.put(groups + parent, { headers, data: { mode: 'block' } }).expect(200)
  const subgroup = await request.get(groups + encodeURIComponent(child), { headers }).expect(200)
  const expected = { mode: 'disabled', inherited_minimum: 'block', effective_mode: 'block' }
  assert.partialDeepStrictEqual(subgroup.body, expected)
  const repository = await request.get(webURL + '/api/repos/' + encodeURIComponent(child) + '/project/secret-protection', { headers }).expect(200)
  assert.partialDeepStrictEqual(repository.body, expected)
})
