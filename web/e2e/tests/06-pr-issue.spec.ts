import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { openBrowser } from '../browser.ts'
import { assertVisible, eventually } from '../assertions.ts'
import { request, signIn } from '../request.ts'
import { execFileSync } from 'node:child_process'
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'fs'
import { tmpdir } from 'os'
import path from 'path'

test('issues: open, assign, unassign, comment and close', async () => {
  const forge = await signIn(webURL, 'admin', adminPassword)
  const headers = {
    Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf, 'Content-Type': 'application/json',
  }
  await request.post(`${forge.baseURL}/api/repos`, {
    headers, data: { name: 'pr-issue-e2e', is_private: false },
  })

  let r = await request.post(
    `${forge.baseURL}/api/repos/admin/pr-issue-e2e/issues`,
    { headers, data: { title: 'Login button missing on mobile', description: 'screenshot attached' } },
  )
  assert.ok(r.ok)
  const issue = r.body as { number: number; state: string }
  assert.equal(issue.number, 1)
  assert.equal(issue.state, 'open')
  const endpoint = `${forge.baseURL}/api/repos/admin/pr-issue-e2e/issues/${issue.number}`
  await request.post(endpoint + '/action', { headers, data: { action: 'assign', username: 'admin' } }).expect(200)
  assert.partialDeepStrictEqual((await request.get(endpoint, { headers })).body, { assignee: 'admin' })
  await request.post(endpoint + '/action', { headers, data: { action: 'assign', username: '' } }).expect(400)
  await request.post(endpoint + '/action', { headers, data: { action: 'unassign' } }).expect(200)
  assert.equal((await request.get(endpoint, { headers })).body.assignee, undefined)

  const username = 'issue-owner'
  const password = crypto.randomUUID() + 'Aa2!'
  await request.post(webURL + '/api/admin/users', {
    headers, data: { username, password, email: username + '@example.test' },
  }).expect(201)
  const member = await signIn(webURL, username, password)
  const memberHeaders = { Cookie: member.cookieJar, 'X-CSRF-Token': member.csrf }
  const assign = { action: 'assign', username }
  await request.post(endpoint + '/action', { headers: memberHeaders, data: assign }).expect(403)
  await request.post(endpoint + '/action', { headers: memberHeaders, data: { action: 'close' } }).expect(403)
  await request.post(endpoint + '/action', { headers, data: assign }).expect(404)
  await request.post(webURL + '/api/repos/admin/pr-issue-e2e/collaborators', {
    headers, data: { username, perm: 'write' },
  }).expect(201)
  await request.post(endpoint + '/action', { headers, data: assign }).expect(200)
  await request.post(endpoint + '/action', { headers, data: assign }).expect(200)
  const inbox = () => request.get(webURL + '/api/notifications', { headers: memberHeaders }).expect(200)
  assert.deepEqual((await inbox()).body.map((n: { kind: string }) => n.kind), ['issue.assigned'])

  r = await request.post(
    `${forge.baseURL}/api/repos/admin/pr-issue-e2e/issues/${issue.number}/comments`,
    { headers, data: { body: 'Reproduced on Safari iOS 17' } },
  )
  assert.ok(r.ok)
  assert.deepEqual((await inbox()).body.map((n: { kind: string }) => n.kind), ['issue.comment', 'issue.assigned'])

  r = await request.post(
    `${forge.baseURL}/api/repos/admin/pr-issue-e2e/issues/${issue.number}/action`,
    { headers, data: { action: 'close' } },
  )
  assert.ok(r.ok)
  const closed = r.body as { state: string }
  assert.equal(closed.state, 'closed')
  await request.post(endpoint + '/action', { headers, data: { action: 'close' } }).expect(200)
  await request.post(endpoint + '/action', { headers, data: { action: 'reopen' } }).expect(200)
  assert.deepEqual((await inbox()).body.map((n: { kind: string }) => n.kind),
    ['issue.reopened', 'issue.closed', 'issue.comment', 'issue.assigned'])
})

test('PR: review a real patch in unified and split views', async (context) => {
  const forge = await signIn(webURL, 'admin', adminPassword)
  const headers = {
    Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf, 'Content-Type': 'application/json',
  }
  const create = await request.post(`${forge.baseURL}/api/repos`, {
    headers, data: { name: 'pr-diff-e2e', is_private: false },
  })
  assert.equal(create.status, 201)
  const repository = `${forge.baseURL}/api/repos/admin/pr-diff-e2e`
  const tmp = mkdtempSync(path.join(tmpdir(), 'forged-e2e-git-'))
  context.after(() => rmSync(tmp, { recursive: true, force: true }))
  const git = (args: string[]) => execFileSync('git', args, { cwd: tmp })
  git(['init', '-q', '-b', 'main'])
  git(['config', 'user.email', 'e2e@example.test'])
  git(['config', 'user.name', 'Forge E2E'])
  git(['config', 'commit.gpgsign', 'false'])
  writeFileSync(path.join(tmp, 'README.md'), '# pr-e2e\n')
  git(['add', '.'])
  const workflow = '.forge/workflow.yaml'
  mkdirSync(path.join(tmp, '.forge'))
  writeFileSync(path.join(tmp, workflow), 'on: [merge_queue]\njobs:\n  check:\n    steps:\n      - run: echo validated\n')
  git(['add', workflow])
  git(['commit', '-qm', 'initial'])
  const remote = new URL('/admin/pr-diff-e2e.git', webURL)
  remote.username = 'admin'
  remote.password = adminPassword
  git(['push', '-q', remote.href, 'main'])
  git(['checkout', '-qb', 'feature/x'])
  writeFileSync(path.join(tmp, 'README.md'), '# Proposed release notes\n')
  git(['commit', '-qam', 'Update notes'])
  writeFileSync(path.join(tmp, 'feature.txt'), 'feature content\n')
  git(['add', '.'])
  git(['commit', '-qm', 'add feature'])
  git(['push', '-q', remote.href, 'feature/x'])

  const r = await request.post(repository + '/prs', {
    headers,
    data: { title: 'Add feature', description: 'see diff', source_branch: 'feature/x', target_branch: 'main' },
  })
  assert.ok(r.ok)
  const pr = r.body as { number: number; state: string }
  assert.ok(pr.number > 0)
  assert.equal(pr.state, 'open')

  const d = await request.get(`${repository}/prs/${pr.number}/diff`, {
    headers: { Cookie: forge.cookieJar },
  })
  assert.ok(d.ok)
  const diff = d.body as { ahead: number; files: unknown[]; commits: unknown[]; head_sha: string }
  assert.equal(diff.ahead, 2)
  assert.equal(diff.files.length, 2)

  const labelURL = repository + '/labels'
  async function createLabel(name: string) {
    const result = await request.post(labelURL, { headers, data: { name, color: '#396646' } }).expect(201)
    return (result.body as { id: number }).id
  }
  const selected = await createLabel('review')
  await createLabel('documentation')
  const detailURL = repository + '/prs/' + pr.number
  async function assignedLabels() {
    const response = await request.get(detailURL).expect(200)
    return (response.body as { labels: { id: number }[] }).labels.map(label => label.id)
  }
  assert.deepEqual(await assignedLabels(), [])
  await request.put(detailURL + '/labels', { headers, data: { label_ids: [selected] } }).expect(204)
  assert.deepEqual(await assignedLabels(), [selected])
  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  await page.context().addCookies(forge.cookieJar.split('; ').map(cookie => {
    const pos = cookie.indexOf('=')
    return { name: cookie.slice(0, pos), value: cookie.slice(pos + 1), url: webURL }
  }))
  await page.goto(webURL + '/admin/pr-diff-e2e/prs/' + pr.number + '?view=diff')
  const file = page.getByRole('region', { name: 'README.md', exact: true })
  const oldLine = file.getByRole('button', { name: /^(在旧版第 1 行添加评论|Comment on old line 1)$/ })
  const newLine = file.getByRole('button', { name: /^(在新版第 1 行添加评论|Comment on new line 1)$/ })
  const editor = file.getByRole('textbox')
  await assertVisible(oldLine)
  await oldLine.click()
  await editor.fill('Check previous heading')
  const split = page.getByRole('radio', { name: /^(并排视图|Side-by-side)$/ })
  await split.click()
  assert.equal(await editor.value(), 'Check previous heading')
  await assertVisible(file.getByRole('columnheader', { name: /^(修改前|Before)$/ }))
  await file.getByRole('button', { name: /^(提交|Submit)$/ }).click()
  await eventually(async () => assert.equal(await editor.count(), 0))
  await assertVisible(file.getByText('Check previous heading'))

  await newLine.click()
  await editor.fill('Review replacement heading')
  await file.getByRole('button', { name: /^(提交|Submit)$/ }).click()
  await eventually(async () => assert.equal(await editor.count(), 0))
  await assertVisible(file.getByText('Review replacement heading'))
  await page.reload()
  await eventually(async () => assert.equal(await split.attribute('aria-checked'), 'true'))
  async function notes() {
    const res = await request.get(detailURL + '/reviews', { headers }).expect(200)
    return res.body as { side: string; file: string; line: number; resolved_at?: string }[]
  }
  assert.deepEqual((await notes()).map(c => [c.side, c.file, c.line]).sort(),
    [['new', 'README.md', 1], ['old', 'README.md', 1]])
  const anchor = { file: 'README.md', line: 1 }
  await request.post(detailURL + '/threads/resolve', { headers, data: { ...anchor, side: 'old' } }).expect(200)
  assert.deepEqual((await notes()).filter(c => c.resolved_at).map(c => c.side), ['old'])
  await request.post(detailURL + '/threads/resolve', { headers, data: { ...anchor, side: 'typo' } }).expect(400)
  await request.post(detailURL + '/threads/resolve', { headers, data: anchor }).expect(200)
  assert.equal((await notes()).filter(c => c.resolved_at).length, 2)
  await request.post(detailURL + '/threads/unresolve', { headers, data: anchor }).expect(200)
  assert.equal((await notes()).filter(c => c.resolved_at).length, 0)

  await request.put(detailURL + '/labels', { headers, data: { label_ids: [] } }).expect(204)
  assert.deepEqual(await assignedLabels(), [])

  await request.put(repository + '/merge-queue', { headers, data: { branch: 'main', workflow } }).expect(200)
  await request.put(detailURL + '/merge-queue', { headers, data: {} }).expect(202)
  await eventually(async () => {
    const current = await request.get(detailURL, { headers }).expect(200)
    assert.partialDeepStrictEqual(current.body, { state: 'merged' })
  }, 20_000)
  git(['push', '-q', remote.href, '--delete', 'feature/x'])
  const merged = await request.get(`${repository}/pulls/${pr.number}/diff`, { headers }).expect(200)
  assert.partialDeepStrictEqual(merged.body, {
    ahead: 2, head_sha: diff.head_sha, commits: diff.commits, files: diff.files,
  })
  await page.reload()
  await assertVisible(page.getByText(/^(提交|Commits)\s*2$/))
  await assertVisible(page.getByText(/^(文件|Files)\s*2$/))
  await assertVisible(file)
  await page.getByText(/^(提交|Commits)\s*2$/).click()
  await assertVisible(page.getByText('Update notes', { exact: true }))
  await assertVisible(page.getByText('add feature', { exact: true }))
})
