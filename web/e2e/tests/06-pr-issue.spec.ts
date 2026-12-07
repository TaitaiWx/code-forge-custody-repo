import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { request, signIn } from '../request.ts'
import { execFileSync } from 'node:child_process'
import { mkdtempSync, rmSync, writeFileSync } from 'fs'
import { tmpdir } from 'os'
import path from 'path'

// Push code via real git CLI (the binary is on PATH for a forged dev box) +
// open an issue + open a PR via API. Verifies the full state transitions.
test('issues: open + comment + close', async () => {
  const forge = await signIn(webURL, 'admin', adminPassword)
  const headers = {
    Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf, 'Content-Type': 'application/json',
  }
  await request.post(`${forge.baseURL}/api/repos`, {
    headers, data: { name: 'pr-issue-e2e', is_private: false },
  })

  // Open issue
  let r = await request.post(
    `${forge.baseURL}/api/repos/admin/pr-issue-e2e/issues`,
    { headers, data: { title: 'Login button missing on mobile', description: 'screenshot attached' } },
  )
  assert.ok(r.ok)
  const issue = r.body as { number: number; state: string }
  assert.equal(issue.number, 1)
  assert.equal(issue.state, 'open')

  // Comment
  r = await request.post(
    `${forge.baseURL}/api/repos/admin/pr-issue-e2e/issues/${issue.number}/comments`,
    { headers, data: { body: 'Reproduced on Safari iOS 17' } },
  )
  assert.ok(r.ok)

  // Close
  r = await request.post(
    `${forge.baseURL}/api/repos/admin/pr-issue-e2e/issues/${issue.number}/action`,
    { headers, data: { action: 'close' } },
  )
  assert.ok(r.ok)
  const closed = r.body as { state: string }
  assert.equal(closed.state, 'closed')
})

test('PR: push branch via git CLI + open PR + check diff endpoint', async () => {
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
  try {
    const git = (args: string[]) => execFileSync('git', args, { cwd: tmp })
    git(['init', '-q', '-b', 'main'])
    git(['config', 'user.email', 'e2e@example.test'])
    git(['config', 'user.name', 'Forge E2E'])
    git(['config', 'commit.gpgsign', 'false'])
    writeFileSync(path.join(tmp, 'README.md'), '# pr-e2e\n')
    git(['add', '.'])
    git(['commit', '-qm', 'initial'])
    const remote = new URL('/admin/pr-diff-e2e.git', webURL)
    remote.username = 'admin'
    remote.password = adminPassword
    git(['push', '-q', remote.href, 'main'])
    git(['checkout', '-qb', 'feature/x'])
    writeFileSync(path.join(tmp, 'feature.txt'), 'feature content\n')
    git(['add', '.'])
    git(['commit', '-qm', 'add feature'])
    git(['push', '-q', remote.href, 'feature/x'])
  } finally {
    rmSync(tmp, { recursive: true, force: true })
  }

  // Open PR
  const r = await request.post(repository + '/prs', {
    headers,
    data: { title: 'Add feature', description: 'see diff', source_branch: 'feature/x', target_branch: 'main' },
  })
  assert.ok(r.ok)
  const pr = r.body as { number: number; state: string }
  assert.ok(pr.number > 0)
  assert.equal(pr.state, 'open')

  // Diff has 1 ahead
  const d = await request.get(`${repository}/prs/${pr.number}/diff`, {
    headers: { Cookie: forge.cookieJar },
  })
  assert.ok(d.ok)
  const diff = d.body as { ahead: number }
  assert.ok(diff.ahead > 0)
})
