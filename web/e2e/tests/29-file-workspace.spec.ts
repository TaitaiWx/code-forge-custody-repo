import assert from 'node:assert/strict'
import { test, type TestContext } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { openBrowser } from '../browser.ts'
import { assertVisible } from '../assertions.ts'
import { request, signIn } from '../request.ts'

async function workspace() {
  const { cookieJar, csrf } = await signIn(webURL, 'admin', adminPassword)
  const headers = { Cookie: cookieJar, 'X-CSRF-Token': csrf }
  const name = 'workspace-' + crypto.randomUUID().slice(0, 10)
  const repo = webURL + '/api/repos/admin/' + name
  await request.post(webURL + '/api/repos', { headers, data: { name, is_private: true } }).expect(201)
  await request.post(repo + '/init', { headers, data: { content: '# Manual' } }).expect(201)
  const initial = await request.put(repo + '/files', {
    headers, data: { path: 'docs/old.md', content: 'Earlier', create_only: true },
  }).expect(200)
  const expected_commit: string = initial.body.sha
  return { repo, headers, expected_commit, url: webURL + '/admin/' + name }
}

test('one workspace commit covers create, update and delete, or publishes nothing', async () => {
  const { repo, headers, expected_commit } = await workspace()
  const files = repo + '/files'
  const update = { action: 'update', path: 'README.md', content: 'Revised' }
  const create = { action: 'create', path: 'docs/new.md', content: 'New' }
  const remove = { action: 'delete', path: 'docs/old.md' }
  const batch = (changes: object[]) => ({ branch: 'main', expected_commit, message: 'Revise docs', changes })
  const send = (changes: object[]) => request.post(files, { headers, data: batch(changes) })
  await request.post(files, { data: batch([update, create]) }).expect(401)
  await request.post(files, { headers, data: { branch: 'main', changes: [create] } }).expect(400)
  await send([]).expect(400)
  await send([{ ...create, action: 'write' }]).expect(400)
  await send([{ ...create, path: '../notes' }]).expect(400)
  await send([create, create]).expect(400)
  await send([create, { ...create, path: 'docs' }]).expect(400)
  await send([create, { ...update, path: 'missing.md' }]).expect(400)
  await send([create, { ...create, path: 'README.md' }]).expect(409)
  await send([remove, { action: 'delete', path: 'README.md' }]).expect(400)
  await send(Array.from({ length: 33 }, (_, i) => ({ ...create, path: String(i) }))).expect(413)
  await request.put(repo + '/secret-protection', { headers, data: { mode: 'block' } }).expect(200)
  const marker = '-----BEGIN OPENSSH ' + 'PRIVATE KEY-----'
  const blocked = await send([update, { ...create, content: marker + '\n' + 'Y'.repeat(48) }]).expect(422)
  assert.ok(!blocked.text.includes(marker))
  const unchanged = await request.get(repo + '/blob/main/README.md', { headers }).expect(200)
  assert.equal(unchanged.headers['x-forge-commit'], expected_commit)
  await request.get(repo + '/blob/main/docs/new.md', { headers }).expect(404)
  const result = await send([remove, update, create, { ...create, path: 'docs/reference/setup.md' }]).expect(200)
  for (const [directory, folder, file] of [['', 'docs', 'README.md'], ['docs', 'reference', 'new.md']]) {
    const tree = repo + '/tree/main/' + directory
    const first = await request.get(tree + '?page=1&per_page=1', { headers }).expect(200)
    const second = await request.get(tree + '?page=2&per_page=1', { headers }).expect(200)
    assert.equal(first.body.total, 2)
    assert.equal(first.body.items[0].Name, folder)
    assert.equal(second.body.items[0].Name, file)
    const full = await request.get(tree, { headers }).expect(200)
    assert.deepEqual([...first.body.items, ...second.body.items], full.body)
    if (!directory) assert.deepEqual(first.body.focus, second.body.items[0])
  }
  const commit = await request.get(repo + '/commits/' + result.body.sha, { headers }).expect(200)
  assert.deepEqual(commit.body.parents, [expected_commit])
  assert.equal(commit.body.files.length, 4)
  await request.get(repo + '/blob/main/docs/old.md', { headers }).expect(404)
  await send([update, create]).expect(409)
  await request.post(repo + '/protections', { headers, data: { pattern: 'main', require_pr: true } }).expect(201)
  await request.post(files, {
    headers, data: { ...batch([update, { ...create, path: 'draft.md' }]), expected_commit: result.body.sha },
  }).expect(403)
  await request.get(repo + '/blob/main/draft.md', { headers }).expect(404)
})

async function openWorkspace(context: TestContext, cookie: string, url: string) {
  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  await page.context().addCookies(cookie.split('; ').map(pair => {
    const separator = pair.indexOf('=')
    return { name: pair.slice(0, separator), value: pair.slice(separator + 1), url: webURL }
  }))
  await page.goto(url + '/edit/main/README.md')
  const editor = page.locator('.monaco-editor .view-lines')
  return { page, editor }
}

test('Monaco retains edits when switching files and submits them together', async context => {
  const { repo, headers, expected_commit, url } = await workspace()
  const { page, editor } = await openWorkspace(context, headers.Cookie, url)
  await editor.click()
  await page.keyboard.press('End')
  await page.keyboard.type(' revised')
  await page.locator('aside button[title="docs"]').click()
  await page.locator('aside button[title="docs/old.md"]').click()
  await assertVisible(page.getByText('Earlier', { exact: true }))
  await editor.click()
  await page.keyboard.press('End')
  await page.keyboard.type(' draft')
  await page.locator('button[aria-pressed][title="README.md"]').click()
  await assertVisible(page.getByText(/revised/))
  const submitted = page.waitForResponse(r => r.url() === repo + '/files' && r.request().method() === 'POST')
  await page.getByRole('button', { name: /^(提交更改|Commit changes)$/ }).click()
  const response = await submitted
  assert.equal(response.status(), 200)
  const head = await request.get(repo + '/commits?ref=main&limit=1', { headers }).expect(200)
  const commit = await request.get(repo + '/commits/' + head.body[0].Hash, { headers }).expect(200)
  assert.deepEqual(commit.body.parents, [expected_commit])
  assert.equal(commit.body.files.length, 2)
  const patch = commit.body.files.map((file: { patch: string }) => file.patch).join('\n')
  assert.match(patch, /Manual revised/)
  assert.match(patch, /Earlier draft/)
})

test('stale workspace keeps both drafts and the concurrent commit intact', async context => {
  const { repo, headers, url } = await workspace()
  const { page, editor } = await openWorkspace(context, headers.Cookie, url)
  await editor.click()
  await page.keyboard.press('End')
  await page.keyboard.type(' local')
  await page.getByRole('button', { name: /^(新建文件|New file)$/ }).click()
  await page.locator('input[name="file-path"]').fill('docs/plan.md')
  await editor.click()
  await page.keyboard.type('Outline')
  const concurrent = await request.put(repo + '/files', { headers, data: { path: 'README.md', content: 'Remote' } }).expect(200)
  const submitted = page.waitForResponse(r => r.url() === repo + '/files' && r.request().method() === 'POST')
  await page.getByRole('button', { name: /^(提交更改|Commit changes)$/ }).click()
  assert.equal((await submitted).status(), 409)
  await assertVisible(page.getByText(/分支已更新|The branch changed/))
  await assertVisible(page.getByText('Outline', { exact: true }))
  await page.locator('button[aria-pressed][title="README.md"]').click()
  await assertVisible(page.getByText(/local/))
  const latest = await request.get(repo + '/blob/main/README.md', { headers }).expect(200)
  assert.equal(latest.headers['x-forge-commit'], concurrent.body.sha)
  await request.get(repo + '/blob/main/docs/plan.md', { headers }).expect(404)
})
