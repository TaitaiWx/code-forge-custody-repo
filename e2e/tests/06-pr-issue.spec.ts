import { test, expect } from './_fixture'
import { execSync } from 'child_process'
import { mkdtempSync, rmSync, writeFileSync } from 'fs'
import { tmpdir } from 'os'
import path from 'path'

test.describe.configure({ mode: 'serial' })

// Push code via real git CLI (the binary is on PATH for a forged dev box) +
// open an issue + open a PR via API. Verifies the full state transitions.
test('issues: open + comment + close', async ({ request, forge }) => {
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
  expect(r.ok()).toBeTruthy()
  const issue = await r.json()
  expect(issue.number).toBe(1)
  expect(issue.state).toBe('open')

  // Comment
  r = await request.post(
    `${forge.baseURL}/api/repos/admin/pr-issue-e2e/issues/${issue.number}/comments`,
    { headers, data: { body: 'Reproduced on Safari iOS 17' } },
  )
  expect(r.ok()).toBeTruthy()

  // Close
  r = await request.post(
    `${forge.baseURL}/api/repos/admin/pr-issue-e2e/issues/${issue.number}/action`,
    { headers, data: { action: 'close' } },
  )
  expect(r.ok()).toBeTruthy()
  const closed = await r.json()
  expect(closed.state).toBe('closed')
})

test('PR: push branch via git CLI + open PR + check diff endpoint', async ({ request, forge }) => {
  const headers = {
    Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf, 'Content-Type': 'application/json',
  }
  // Use the repo created above
  const tmp = mkdtempSync(path.join(tmpdir(), 'forged-e2e-git-'))
  try {
    const env = { ...process.env }
    execSync('git init -q -b main', { cwd: tmp, env })
    execSync('git config user.email a@b', { cwd: tmp, env })
    execSync('git config user.name e2e', { cwd: tmp, env })
    writeFileSync(path.join(tmp, 'README.md'), '# pr-e2e\n')
    execSync('git add . && git commit -qm "initial"', { cwd: tmp, env })
    execSync(
      `git remote add origin http://admin:testpass1234@127.0.0.1:${forge.port}/admin/pr-issue-e2e.git`,
      { cwd: tmp, env },
    )
    execSync('git push -q origin main', { cwd: tmp, env })

    execSync('git checkout -qb feature/x', { cwd: tmp, env })
    writeFileSync(path.join(tmp, 'feature.txt'), 'feature content\n')
    execSync('git add . && git commit -qm "add feature"', { cwd: tmp, env })
    execSync('git push -q origin feature/x', { cwd: tmp, env })
  } finally {
    // cleanup left to OS
  }
  rmSync(tmp, { recursive: true, force: true })

  // Open PR
  const r = await request.post(`${forge.baseURL}/api/repos/admin/pr-issue-e2e/prs`, {
    headers,
    data: { title: 'Add feature', description: 'see diff', source_branch: 'feature/x', target_branch: 'main' },
  })
  expect(r.ok()).toBeTruthy()
  const pr = await r.json()
  expect(pr.number).toBeGreaterThan(0)
  expect(pr.state).toBe('open')

  // Diff has 1 ahead
  const d = await request.get(`${forge.baseURL}/api/repos/admin/pr-issue-e2e/prs/${pr.number}/diff`, {
    headers: { Cookie: forge.cookieJar },
  })
  expect(d.ok()).toBeTruthy()
  const diff = await d.json()
  expect(diff.ahead).toBeGreaterThan(0)
})
