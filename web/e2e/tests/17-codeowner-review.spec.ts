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

test('a path needs independent approvals from its development and security groups', async () => {
  const admin = await signIn(webURL, 'admin', adminPassword)
  const headers = { Cookie: admin.cookieJar, 'X-CSRF-Token': admin.csrf }
  const owner = 'owner-review'
  const name = 'protected-path'
  const api = webURL + '/api/repos/' + owner + '/' + name
  await request.post(webURL + '/api/orgs', { headers, data: { name: owner } }).expect(201)
  for (const group of ['development', 'security']) {
    await request.post(webURL + '/api/groups/subgroups', { headers, data: { parent_path: owner, name: group } }).expect(201)
  }
  async function reviewer(username: string, group: string) {
    const password = crypto.randomUUID() + 'Aa2!'
    await request.post(webURL + '/api/admin/users', {
      headers, data: { username, password, email: username + '@example.test' },
    }).expect(201)
    for (const path of [owner, owner + '/' + group]) {
      await request.post(webURL + '/api/orgs/' + encodeURIComponent(path) + '/members', {
        headers, data: { username, role: 'member' },
      }).expect(204)
    }
    const account = await signIn(webURL, username, password)
    return { Cookie: account.cookieJar, 'X-CSRF-Token': account.csrf }
  }
  const first = await reviewer('owner-first', 'development')
  const second = await reviewer('owner-second', 'development')
  const security = await reviewer('owner-security', 'security')
  await request.post(webURL + '/api/repos', { headers, data: { owner, name, is_private: true } }).expect(201)
  await request.post(api + '/init', { headers, data: {} }).expect(201)
  await request.put(api + '/files', { headers, data: {
    branch: 'main', path: '.forge/CODEOWNERS', message: 'Set path approval requirements',
    content: 'backend/ 2: @owner-review/development @owner-first | 1: @owner-review/security\n',
  } }).expect(200)
  await request.post(api + '/protections', { headers, data: {
    pattern: 'main', require_pr: true, require_codeowner_review: true,
  } }).expect(201)
  await request.post(api + '/fork', { headers, data: {} }).expect(201)
  await request.put(webURL + '/api/repos/admin/' + name + '/files', { headers, data: {
    branch: 'main', path: 'backend/settings.toml', message: 'Set timeout', content: 'timeout = 30\n',
  } }).expect(200)
  const created = await request.post(api + '/cross-fork-prs', { headers, data: {
    title: 'Set service timeout', source_owner: 'admin', source_name: name, source_branch: 'main', target_branch: 'main',
  } }).expect(201)
  const pr = api + '/prs/' + created.body.number
  const { head_sha } = (await request.get(pr + '/diff', { headers }).expect(200)).body as { head_sha: string }
  const approve = (credentials: typeof headers) => request.post(pr + '/review-action', {
    headers: credentials, data: { action: 'approve', head_sha },
  }).expect(204)
  const merge = () => request.post(pr + '/action', { headers, data: { action: 'merge' } })
  await approve(first)
  assert.match((await merge().expect(403)).body.error, /1 of 2/)
  await approve(second)
  assert.match((await merge().expect(403)).body.error, /0 of 1/)
  await approve(security)
  await merge().expect(200)
})
