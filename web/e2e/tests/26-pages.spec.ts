import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { request, signIn } from '../request.ts'

test('Pages restricts publication, pins the selected tree and revokes access on removal', async () => {
  const { cookieJar, csrf } = await signIn(webURL, 'admin', adminPassword)
  const headers = { Cookie: cookieJar, 'X-CSRF-Token': csrf }
  const name = 'pages-' + crypto.randomUUID().slice(0, 10)
  const repo = webURL + '/api/repos/admin/' + name
  const create = await request.post(webURL + '/api/repos', { headers, data: { name, is_private: true } }).expect(201)
  const site = webURL + '/-/pages/' + create.body.id + '/'
  await request.post(repo + '/init', { headers, data: { content: '# Outside' } }).expect(201)
  const publish = (directory: string, public_access: boolean) => request.put(repo + '/pages', {
    headers, data: { branch: 'main', directory, public_access },
  })
  await publish('docs', false).expect(400)
  await publish('../', false).expect(400)
  const write = (content: string) => request.put(repo + '/files', { headers, data: { path: 'docs/index.html', content } })
  await write('<h1>First</h1>').expect(200)
  await publish('docs', true).expect(403)
  await publish('docs', false).expect(200)
  await request.get(site).expect(404)
  await request.get(site + 'README.md', { headers }).expect(404)
  await write('<h1>Next</h1>').expect(200)
  const pinned = await request.get(site, { headers }).expect(200)
  assert.match(pinned.headers['content-security-policy'], /sandbox/)
  assert.equal(pinned.text, '<h1>First</h1>')
  await request.patch(repo, { headers, data: { is_private: false } }).expect(200)
  await request.get(site).expect(404)
  await publish('docs', true).expect(200)
  assert.equal((await request.get(site).expect(200)).text, '<h1>Next</h1>')
  const settings = await request.get(repo + '/pages', { headers }).expect(200)
  const domains: string[] = settings.body.domains
  for (const host of domains) {
    const routed = { headers: { Host: host } }
    const landing = await request.get(webURL + '/', routed).expect(200)
    assert.equal(landing.text, '<h1>Next</h1>')
    assert.doesNotMatch(landing.headers['content-security-policy'], /sandbox/)
    await request.get(webURL + '/api/auth/me', routed).expect(404)
    await request.post(webURL + '/', routed).expect(405)
  }
  await request.patch(repo, { headers, data: { is_private: true } }).expect(200)
  await request.get(site).expect(404)
  for (const host of domains) {
    await request.get(webURL + '/', { headers: { ...headers, Host: host } }).expect(404)
  }
  await request.patch(repo, { headers, data: { is_private: false } }).expect(200)
  await request.get(site).expect(404)
  await request.get(site, { headers }).expect(200)
  await request.delete(repo + '/pages', { headers }).expect(204)
  await request.get(site, { headers }).expect(404)
})
