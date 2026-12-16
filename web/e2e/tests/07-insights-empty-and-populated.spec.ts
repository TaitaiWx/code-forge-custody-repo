import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { request, signIn } from '../request.ts'

test('insights track commit previews, pagination and changes to the default branch', async () => {
  const forge = await signIn(webURL, 'admin', adminPassword)
  const headers = { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf, 'Content-Type': 'application/json' }
  const name = 'insights-' + crypto.randomUUID().slice(0, 10)
  const repo = `${forge.baseURL}/api/repos/admin/${name}`
  await request.post(`${forge.baseURL}/api/repos`, {
    headers, data: { name, is_private: true },
  }).expect(201)
  const r = await request.get(repo + '/insights', { headers }).expect(200)
  const j = r.body as Record<string, unknown>
  assert.ok(Array.isArray(j.commits_per_week))
  assert.ok(Array.isArray(j.top_contributors))
  assert.ok(Array.isArray(j.languages))
  assert.equal(j.total_commits, 0)
  assert.equal(j.default_branch, 'main')

  await request.post(repo + '/init', { headers, data: { content: '# Repository' } }).expect(201)
  const initial = await request.get(repo + '/insights', { headers }).expect(200)
  const week = initial.body.commits_per_week.find((w: { count: number }) => w.count > 0)
  assert.equal(week.count, 1)
  assert.equal(week.recent[0].hash, initial.body.head)
  assert.ok(week.recent[0].author && week.recent[0].subject)
  const day = week.recent[0].timestamp.slice(0, 10)
  assert.ok(week.week_start <= day && day <= week.week_end)
  const page = repo + '/insights?week_start=' + week.week_start + '&head=' + initial.body.head
  await request.get(page).expect(401)
  const more = await request.get(page + '&offset=1', { headers }).expect(200)
  assert.deepEqual(more.body.recent, [])
  await request.put(repo + '/files', {
    headers, data: { path: 'src/lib.rs', content: 'pub fn run() {}', create_only: true },
  }).expect(200)
  await request.get(page, { headers }).expect(409)
  const updated = await request.get(repo + '/insights', { headers }).expect(200)
  assert.equal(updated.body.total_commits, 2)
  assert.ok(updated.body.languages.some((language: { lang: string; bytes: number }) =>
    language.lang === 'Rust' && language.bytes === 'pub fn run() {}'.length))
})
