import { execFileSync } from 'node:child_process'
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { test, expect } from './_fixture'

test.describe.configure({ mode: 'serial' })

test.describe('PR auto-merge API', () => {
  let baseURL = ''
  let csrf = ''
  let cookieJar = ''
  let prNumber = 0

  test.beforeAll(async ({ forge }) => {
    baseURL = forge.baseURL
    csrf = forge.csrf
    cookieJar = forge.cookieJar

    const headers = {
      'Content-Type': 'application/json',
      'Cookie': cookieJar,
      'X-CSRF-Token': csrf,
    }
    const repo = await fetch(`${baseURL}/api/repos`, {
      method: 'POST', headers,
      body: JSON.stringify({ name: 'am-demo', is_private: false }),
    })
    expect(repo.status, await repo.clone().text()).toBe(201)

    const worktree = mkdtempSync(join(tmpdir(), 'forged-auto-merge-'))
    try {
      const git = (args: string[]) => execFileSync('git', args, { cwd: worktree })
      git(['init', '-qb', 'main'])
      git(['config', 'user.name', 'Playwright'])
      git(['config', 'user.email', 'playwright@example.test'])
      git(['config', 'commit.gpgsign', 'false'])
      writeFileSync(join(worktree, 'README.md'), '# Auto-merge fixture\n')
      git(['add', 'README.md'])
      git(['commit', '-qm', 'Seed target branch'])
      git(['switch', '-qc', 'feature'])
      writeFileSync(join(worktree, 'README.md'), '# Proposed change\n')
      git(['commit', '-qam', 'Seed source branch'])
      const remote = new URL(`${baseURL}/admin/am-demo.git`)
      remote.username = 'admin'
      remote.password = 'testpass1234'
      git(['push', '-q', remote.href, 'main', 'feature'])
    } finally {
      rmSync(worktree, { recursive: true, force: true })
    }

    const create = await fetch(`${baseURL}/api/repos/admin/am-demo/prs`, {
      method: 'POST', headers,
      body: JSON.stringify({ title: 'Proposed change', source_branch: 'feature', target_branch: 'main' }),
    })
    expect(create.status, await create.clone().text()).toBe(201)
    const body = await create.json() as { number: number }
    prNumber = body.number
  })

  test('PR detail JSON exposes auto_merge field (initially absent)', async ({ request }) => {
    const r = await request.get(`${baseURL}/api/repos/admin/am-demo/pulls/${prNumber}`, {
      headers: { Cookie: cookieJar },
    })
    expect(r.status()).toBe(200)
    const body = await r.json() as Record<string, unknown>
    // Before arming, the field is absent (omitempty). After arming, it's
    // populated with the armed config.
    expect(body.auto_merge).toBeFalsy()
  })

  test('PUT auto-merge writes through, GET hydrates back', async ({ request }) => {
    const arm = await request.put(`${baseURL}/api/repos/admin/am-demo/pulls/${prNumber}/auto-merge`, {
      headers: { Cookie: cookieJar, 'X-CSRF-Token': csrf },
      data: { style: 'squash' },
    })
    expect(arm.status()).toBe(200)
    const armBody = await arm.json() as Record<string, unknown>
    expect(armBody.armed).toBe(true)

    const detail = await request.get(`${baseURL}/api/repos/admin/am-demo/pulls/${prNumber}`, {
      headers: { Cookie: cookieJar },
    })
    const body = await detail.json() as { auto_merge?: { style?: string; armed_by?: string } }
    expect(body.auto_merge?.style, JSON.stringify(body)).toBe('squash')
    expect(body.auto_merge?.armed_by).toBe('admin')
  })

  test('DELETE auto-merge clears the arm', async ({ request }) => {
    const del = await request.delete(`${baseURL}/api/repos/admin/am-demo/pulls/${prNumber}/auto-merge`, {
      headers: { Cookie: cookieJar, 'X-CSRF-Token': csrf },
    })
    expect(del.status()).toBe(204)

    const detail = await request.get(`${baseURL}/api/repos/admin/am-demo/pulls/${prNumber}`, {
      headers: { Cookie: cookieJar },
    })
    const body = await detail.json() as Record<string, unknown>
    expect(body.auto_merge).toBeFalsy()
  })
})

test.describe('Manual-gated job protocol', () => {
  let baseURL = ''
  let csrf = ''
  let cookieJar = ''

  test.beforeAll(async ({ forge }) => {
    baseURL = forge.baseURL
    csrf = forge.csrf
    cookieJar = forge.cookieJar
  })

  test('trigger endpoint refuses a non-existent job with 4xx (no crash)', async ({ request }) => {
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
    expect(r.status()).toBeGreaterThanOrEqual(400)
    expect(r.status()).toBeLessThan(500)
  })
})

test('all PR workflows must pass before an armed pull request merges', async ({ forge, request }) => {
  test.setTimeout(45_000)
  const headers = { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf }
  const name = 'auto-merge-after-manual-ci'
  const api = `${forge.baseURL}/api/repos/admin/${name}`
  const created = await request.post(`${forge.baseURL}/api/repos`, {
    headers, data: { name, is_private: true },
  })
  expect(created.status()).toBe(201)
  const checkout = mkdtempSync(join(tmpdir(), 'forged-manual-job-'))
  try {
    const git = (args: string[]) => execFileSync('git', args, { cwd: checkout })
    git(['init', '-qb', 'main'])
    git(['config', 'user.name', 'Playwright'])
    git(['config', 'user.email', 'playwright@example.test'])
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
    remote.password = 'testpass1234'
    git(['push', '-q', remote.href, 'main', 'feature'])
  } finally {
    rmSync(checkout, { recursive: true, force: true })
  }

  const opened = await request.post(api + '/pulls', {
    headers, data: { title: 'Require a manual CI run', source_branch: 'feature', target_branch: 'main' },
  })
  expect(opened.status()).toBe(201)
  const { number } = await opened.json() as { number: number }
  const pull = api + '/pulls/' + number
  const jobs = new Map<number, number>()
  await expect.poll(async () => {
    const list = await request.get(api + '/pipelines', { headers })
    expect(list.ok()).toBeTruthy()
    const pipelines = await list.json() as { id: number; trigger: string }[]
    jobs.clear()
    for (const pipeline of pipelines.filter(row => row.trigger === 'pull_request')) {
      const detail = await request.get(api + '/pipelines/' + pipeline.id, { headers })
      expect(detail.ok()).toBeTruthy()
      const result = await detail.json() as { jobs: { id: number; status: string }[] }
      const job = result.jobs.find(row => row.status === 'manual_pending')
      if (job) jobs.set(pipeline.id, job.id)
    }
    return jobs.size
  }, { timeout: 15_000 }).toBe(2)

  const [newer, older] = [...jobs.entries()].sort(([first], [second]) => second - first)
  const run = async ([pipelineID, jobID]: [number, number]) => {
    const pipeline = api + `/pipelines/${pipelineID}`
    const trigger = await request.post(pipeline + `/jobs/${jobID}/trigger`, { headers })
    expect(trigger.status()).toBe(204)
    await expect.poll(async () => {
      const response = await request.get(pipeline, { headers })
      expect(response.ok()).toBeTruthy()
      const result = await response.json() as { pipeline: { status: string } }
      return result.pipeline.status
    }, { timeout: 12_000 }).toBe('success')
  }

  const armed = await request.put(pull + '/auto-merge', { headers, data: { style: 'squash' } })
  expect(armed.status()).toBe(200)
  await run(newer)
  // Allow an auto-merge reconciliation while the older check remains pending.
  await new Promise(resolve => setTimeout(resolve, 6_000))
  const waiting = await request.get(pull, { headers })
  expect(await waiting.json()).toMatchObject({ state: 'open', auto_merge: { armed_by: 'admin' } })
  await run(older)
  await expect.poll(async () => {
    const response = await request.get(pull, { headers })
    expect(response.ok()).toBeTruthy()
    const result = await response.json() as { state: string }
    return result.state
  }, { timeout: 15_000 }).toBe('merged')
  const pipelines = await request.get(api + '/pipelines', { headers })
  expect(pipelines.ok()).toBeTruthy()
  const runs = await pipelines.json() as { id: number; status: string }[]
  expect(runs.sort((first, second) => second.id - first.id)).toMatchObject([
    { id: newer[0], status: 'success' }, { id: older[0], status: 'success' },
  ])
  const logs = await request.get(api + '/jobs/' + older[1] + '/logs', { headers })
  expect(await logs.json()).toEqual(expect.arrayContaining([
    expect.objectContaining({ line: 'manual approval ran' }),
  ]))
})
