import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { request, signIn } from '../request.ts'
import { eventually } from '../assertions.ts'
import { execFileSync } from 'node:child_process'
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

test('PR auto-merge API', async (scenario) => {
  const { baseURL, csrf, cookieJar } = await signIn(webURL, 'admin', adminPassword)
  const headers = {
    'Content-Type': 'application/json',
    'Cookie': cookieJar,
    'X-CSRF-Token': csrf,
  }
  await request.post(`${baseURL}/api/repos`, {
    headers, data: { name: 'am-demo', is_private: false },
  }).expect(201)

  const worktree = mkdtempSync(join(tmpdir(), 'forged-auto-merge-'))
  try {
    const git = (args: string[]) => execFileSync('git', args, { cwd: worktree })
    git(['init', '-qb', 'main'])
    git(['config', 'user.name', 'Forge E2E'])
    git(['config', 'user.email', 'forge-e2e@example.test'])
    git(['config', 'commit.gpgsign', 'false'])
    writeFileSync(join(worktree, 'README.md'), '# Auto-merge sample\n')
    git(['add', 'README.md'])
    git(['commit', '-qm', 'Seed target branch'])
    git(['switch', '-qc', 'feature'])
    writeFileSync(join(worktree, 'README.md'), '# Proposed change\n')
    git(['commit', '-qam', 'Seed source branch'])
    const remote = new URL(`${baseURL}/admin/am-demo.git`)
    remote.username = 'admin'
    remote.password = adminPassword
    git(['push', '-q', remote.href, 'main', 'feature'])
  } finally {
    rmSync(worktree, { recursive: true, force: true })
  }

  const create = await request.post(`${baseURL}/api/repos/admin/am-demo/prs`, {
    headers, data: { title: 'Proposed change', source_branch: 'feature', target_branch: 'main' },
  }).expect(201)
  const { number: prNumber } = create.body as { number: number }

  await scenario.test('PR detail JSON exposes auto_merge field (initially absent)', async () => {
    const r = await request.get(`${baseURL}/api/repos/admin/am-demo/pulls/${prNumber}`, {
      headers: { Cookie: cookieJar },
    })
    assert.equal(r.status, 200)
    const body = r.body as Record<string, unknown>
    // Before arming, the field is absent (omitempty). After arming, it's
    // populated with the armed config.
    assert.ok(!body.auto_merge)
  })

  await scenario.test('PUT auto-merge writes through, GET hydrates back', async () => {
    const arm = await request.put(`${baseURL}/api/repos/admin/am-demo/pulls/${prNumber}/auto-merge`, {
      headers: { Cookie: cookieJar, 'X-CSRF-Token': csrf },
      data: { style: 'squash' },
    })
    assert.equal(arm.status, 200)
    const armBody = arm.body as Record<string, unknown>
    assert.equal(armBody.armed, true)

    const detail = await request.get(`${baseURL}/api/repos/admin/am-demo/pulls/${prNumber}`, {
      headers: { Cookie: cookieJar },
    })
    const body = detail.body as { auto_merge?: { style?: string; armed_by?: string } }
    assert.equal(body.auto_merge?.style, 'squash', JSON.stringify(body))
    assert.equal(body.auto_merge?.armed_by, 'admin')
  })

  await scenario.test('DELETE auto-merge clears the arm', async () => {
    const del = await request.delete(`${baseURL}/api/repos/admin/am-demo/pulls/${prNumber}/auto-merge`, {
      headers: { Cookie: cookieJar, 'X-CSRF-Token': csrf },
    })
    assert.equal(del.status, 204)

    const detail = await request.get(`${baseURL}/api/repos/admin/am-demo/pulls/${prNumber}`, {
      headers: { Cookie: cookieJar },
    })
    const body = detail.body as Record<string, unknown>
    assert.ok(!body.auto_merge)
  })
})

test('trigger endpoint refuses a non-existent job with 4xx (no crash)', async () => {
  const { baseURL, csrf, cookieJar } = await signIn(webURL, 'admin', adminPassword)
  // Verify the endpoint doesn't panic on a bogus path — the literal
  // failure mode this guards against: future code change introduces a
  // `u.ID` reference without a nil check (Phase 7 bug pattern), curl gets
  // empty reply, we never know until a customer reports it.
  const r = await request.post(
    `${baseURL}/api/repos/admin/no-such-repo/pipelines/999999/jobs/999999/trigger`,
    { headers: { Cookie: cookieJar, 'X-CSRF-Token': csrf } },
  )
  // Either 404 (repo gone) or 4xx generally — what we MUST NOT see is
  // 500 or an empty reply (the panic+recover failure mode).
  assert.ok(r.status >= 400)
  assert.ok(r.status < 500)
})

test('all PR workflows must pass before an armed pull request merges', { timeout: 45_000 }, async () => {
  const forge = await signIn(webURL, 'admin', adminPassword)
  const headers = { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf }
  const name = 'auto-merge-after-manual-ci'
  const api = `${forge.baseURL}/api/repos/admin/${name}`
  const created = await request.post(`${forge.baseURL}/api/repos`, {
    headers, data: { name, is_private: true },
  })
  assert.equal(created.status, 201)
  const checkout = mkdtempSync(join(tmpdir(), 'forged-manual-job-'))
  try {
    const git = (args: string[]) => execFileSync('git', args, { cwd: checkout })
    git(['init', '-qb', 'main'])
    git(['config', 'user.name', 'Forge E2E'])
    git(['config', 'user.email', 'forge-e2e@example.test'])
    git(['config', 'commit.gpgsign', 'false'])
    mkdirSync(join(checkout, '.forge'))
    const workflow = [
      'on: [pull_request]', 'jobs:', '  verify:', '    when: manual',
      '    steps:', '      - run: echo manual approval ran', '',
    ].join('\n')
    writeFileSync(join(checkout, '.forge/workflow.yaml'), workflow)
    writeFileSync(join(checkout, '.forge/workflow.yml'), workflow)
    git(['add', '.forge'])
    git(['commit', '-qm', 'Seed manual workflow'])
    git(['switch', '-qc', 'feature'])
    writeFileSync(join(checkout, 'manual.txt'), 'validated change\n')
    git(['add', 'manual.txt'])
    git(['commit', '-qm', 'Prepare proposed change'])
    const remote = new URL(`${forge.baseURL}/admin/${name}.git`)
    remote.username = 'admin'
    remote.password = adminPassword
    git(['push', '-q', remote.href, 'main', 'feature'])
  } finally {
    rmSync(checkout, { recursive: true, force: true })
  }

  const opened = await request.post(api + '/pulls', {
    headers, data: { title: 'Require a manual CI run', source_branch: 'feature', target_branch: 'main' },
  })
  assert.equal(opened.status, 201)
  const { number } = opened.body as { number: number }
  const pull = api + '/pulls/' + number
  const jobs = new Map<number, number>()
  await eventually(async () => {
    const list = await request.get(api + '/pipelines', { headers })
    assert.ok(list.ok)
    const pipelines = list.body as { id: number; trigger: string }[]
    jobs.clear()
    for (const pipeline of pipelines.filter(row => row.trigger === 'pull_request')) {
      const detail = await request.get(api + '/pipelines/' + pipeline.id, { headers })
      assert.ok(detail.ok)
      const result = detail.body as { jobs: { id: number; status: string }[] }
      const job = result.jobs.find(row => row.status === 'manual_pending')
      if (job) jobs.set(pipeline.id, job.id)
    }
    assert.equal(jobs.size, 2)
  }, 15_000)

  const [newer, older] = [...jobs.entries()].sort(([first], [second]) => second - first)
  const run = async ([pipelineID, jobID]: [number, number]) => {
    const pipeline = api + `/pipelines/${pipelineID}`
    const trigger = await request.post(pipeline + `/jobs/${jobID}/trigger`, { headers })
    assert.equal(trigger.status, 204)
    await eventually(async () => {
      const response = await request.get(pipeline, { headers })
      assert.ok(response.ok)
      const result = response.body as { pipeline: { status: string } }
      assert.equal(result.pipeline.status, 'success')
    }, 12_000)
  }

  const armed = await request.put(pull + '/auto-merge', { headers, data: { style: 'squash' } })
  assert.equal(armed.status, 200)
  await run(newer)
  // Allow an auto-merge reconciliation while the older check remains pending.
  await new Promise(resolve => setTimeout(resolve, 6_000))
  const waiting = await request.get(pull, { headers })
  assert.partialDeepStrictEqual(waiting.body, { state: 'open', auto_merge: { armed_by: 'admin' } })
  await run(older)
  await eventually(async () => {
    const response = await request.get(pull, { headers })
    assert.ok(response.ok)
    const result = response.body as { state: string }
    assert.equal(result.state, 'merged')
  }, 15_000)
  const pipelines = await request.get(api + '/pipelines', { headers })
  assert.ok(pipelines.ok)
  const runs = pipelines.body as { id: number; status: string }[]
  assert.equal(runs.length, 2)
  assert.partialDeepStrictEqual(runs.sort((first, second) => second.id - first.id), [
    { id: newer[0], status: 'success' }, { id: older[0], status: 'success' },
  ])
  const logs = await request.get(api + '/jobs/' + older[1] + '/logs', { headers })
  assert.partialDeepStrictEqual(logs.body, [{ line: 'manual approval ran' }])
})
