import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { openBrowser } from '../browser.ts'
import { request, signIn } from '../request.ts'
import { assertVisible, eventually } from '../assertions.ts'
import { execFileSync } from 'node:child_process'
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

type RunDetails = {
  pipeline: { commit_sha: string; workflow_sha?: string; status: string }
  jobs: {
    id: number
    status: string
    dependency_ids: number[]
    runs_on: string[]
    runner?: { id: number; name: string; executor: string }
    claimed_at?: string
    started_at?: string
  }[]
}

test('require dependency and static analysis reports in a merge queue and view the Runner reports', async (context) => {
  const forge = await signIn(webURL, 'admin', adminPassword)
  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  const headers = { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf }
  const repo = forge.baseURL + '/admin/merge-queue-ui'
  const api = forge.baseURL + '/api/repos/admin/merge-queue-ui'
  const created = await request.post(forge.baseURL + '/api/repos', {
    headers, data: { name: 'merge-queue-ui', is_private: true },
  })
  assert.equal(created.status, 201)
  const { id: repoID } = created.body as { id: number }
  const checkout = mkdtempSync(join(tmpdir(), 'forge-merge-queue-e2e-'))
  let workflowRevision = ''
  try {
    const git = (args: string[]) => execFileSync('git', args, { cwd: checkout })
    git(['init', '-qb', 'main'])
    git(['config', 'user.name', 'Forge E2E'])
    git(['config', 'user.email', 'forge-e2e@example.test'])
    git(['config', 'commit.gpgsign', 'false'])
    mkdirSync(join(checkout, '.forge'))
    writeFileSync(join(checkout, '.forge/workflow.yaml'), [
      'on: [merge_queue]', 'jobs:', '  validate:', '    runs-on: [self-hosted]',
      '    steps:', '      - run: test -f candidate.txt',
      '  validation-summary:', '    needs: [validate]', '    runs-on: [self-hosted]',
      '    steps:', '      - run: git rev-parse HEAD', '',
    ].join('\n'))
    git(['add', '.'])
    git(['commit', '-qm', 'Seed validation workflow'])
    workflowRevision = git(['rev-parse', 'HEAD']).toString().trim()
    git(['switch', '-qc', 'candidate'])
    writeFileSync(join(checkout, 'candidate.txt'), 'candidate\n')
    git(['add', '.'])
    git(['commit', '-qm', 'Add candidate'])
    const remote = new URL(repo + '.git')
    remote.username = 'admin'
    remote.password = adminPassword
    git(['push', '-q', remote.href, 'main', 'candidate'])
  } finally {
    rmSync(checkout, { recursive: true, force: true })
  }
  const pr = await request.post(api + '/pulls', {
    headers, data: { title: 'Validate candidate', source_branch: 'candidate', target_branch: 'main' },
  })
  assert.equal(pr.status, 201)
  const { number } = pr.body as { number: number }

  await page.goto(forge.baseURL + '/login')
  await page.getByRole('textbox').first().fill('admin')
  await page.locator('input[type="password"]').fill(adminPassword)
  await page.getByRole('button', { name: /^登录$|^Sign in$/i }).click()
  await eventually(() => assert.match(page.url(), /\/repos/))
  const settingsURL = api + '/merge-queue'
  let releaseSettings!: () => void
  let settingsRequested = false
  const pendingSettings = new Promise<void>((resolve) => { releaseSettings = resolve })
  await page.route(settingsURL, async (route) => {
    settingsRequested = true
    await pendingSettings
    await route.continue()
  }, { times: 1 })
  const queueSettings = page.getByRole('region', { name: /^合并队列$|^Merge queue$/ })
  const dependencyScanJob = queueSettings.getByLabel(/依赖扫描作业|Dependency scan job/)
  try {
    await page.goto(repo + '/settings')
    // Puppeteer's request listeners run in order. Observe the paused request inside its handler.
    await eventually(() => assert.ok(settingsRequested), 10_000)
    await eventually(async () => assert.equal(await dependencyScanJob.visible(), false))
  } finally {
    releaseSettings()
  }
  await dependencyScanJob.fill('validate')
  await queueSettings.getByLabel(/静态扫描作业|SAST job/).fill('validate')
  await queueSettings.getByRole('button', { name: /^保存$|^Save$/ }).click()
  await assertVisible(queueSettings.getByText('.forge/workflow.yaml', { exact: true }))
  await assertVisible(queueSettings.getByText(/必需扫描 validate|Required scan validate/))
  await assertVisible(queueSettings.getByText(/必需静态扫描 validate|Required SAST job validate/))

  await page.goto(repo + '/prs/' + number)
  const queue = page.getByRole('region', { name: /^合并队列$|^Merge queue$/ })
  await eventually(async () => assert.equal(await page.getByRole('button', { name: /^Merge$/ }).count(), 0))
  await page.getByRole('button', { name: /加入合并队列|Add to merge queue/ }).click()
  const pipelineLink = queue.getByRole('link', { name: /查看验证流水线|View validation pipeline/ })
  await assertVisible(pipelineLink, 15_000)
  assert.equal(await queue.getByText(/^(查看队列|View queue)$/).count(), 0)
  const runID = (await pipelineLink.attribute('href'))?.split('/').pop()
  assert.ok(runID)
  const runURL = api + '/pipelines/' + runID
  const queued = await request.get(runURL, { headers }).expect(200)
  const { jobs: [waiting, downstream], pipeline } = queued.body as RunDetails
  assert.equal(pipeline.workflow_sha, workflowRevision)
  assert.notEqual(pipeline.commit_sha, workflowRevision)
  assert.deepEqual(waiting.dependency_ids, [])
  assert.deepEqual(downstream.dependency_ids, [waiting.id])
  assert.deepEqual(waiting.runs_on, ['self-hosted'])
  assert.equal(waiting.runner, undefined)
  assert.equal(waiting.claimed_at, undefined)
  const historyURL = forge.baseURL + '/api/pipelines?' + new URLSearchParams({
    owner: 'admin', repository: 'merge-queue-ui', commit: pipeline.commit_sha,
  })
  await eventually(async () => {
    const detail = await request.get(runURL, { headers }).expect(200)
    const [upstream, blocked] = (detail.body as RunDetails).jobs
    assert.equal(upstream.status, 'queued-external')
    assert.equal(blocked.status, 'pending')
    assert.equal((detail.body as RunDetails).pipeline.status, 'pending')
    const history = await request.get(historyURL, { headers }).expect(200)
    assert.partialDeepStrictEqual(history.body, {
      items: [{ id: Number(runID), status: 'pending', focus_job_id: upstream.id, jobs_total: 2, jobs_finished: 0 }],
    })
  }, 10_000)
  const runner = await request.post(forge.baseURL + '/api/runners', {
    headers, data: { name: 'dependency-report-runner', scope: 'repo', repo_id: repoID, labels: ['self-hosted'] },
  })
  assert.equal(runner.status, 201)
  const { token, runner: registration } = runner.body as { token: string; runner: { id: number } }
  let jobToken = ''
  await eventually(async () => {
    const claim = await request.post(forge.baseURL + '/api/runners/claim', {
      headers: { Authorization: 'Bearer ' + token, 'X-Forge-Merge-Queue': '1' },
    })
    assert.equal(claim.status, 200)
    jobToken = (claim.body as { token: string }).token
  }, 10_000)

  const assigned = await request.get(runURL, { headers }).expect(200)
  const [running] = (assigned.body as RunDetails).jobs
  assert.equal((assigned.body as RunDetails).pipeline.status, 'running')
  assert.equal(running.id, waiting.id)
  assert.deepEqual(running.runner, { id: registration.id, name: 'dependency-report-runner', executor: 'external' })
  assert.ok(running.claimed_at && Number.isFinite(Date.parse(running.claimed_at)))
  assert.equal(running.started_at, running.claimed_at)
  assert.ok(!('runner_token_hash' in running))
  const report = await request.put(forge.baseURL + '/api/ci/dependency-report', {
    headers: { Authorization: 'Bearer ' + jobToken }, data: {
      results: [{
        source: { path: 'package-lock.json' },
        packages: [{
          package: { name: 'sample-lib', version: '1.2.3', ecosystem: 'npm' },
          vulnerabilities: [{ id: 'TEST-2026-001', details: 'raw detail omitted from Forge' }],
        }],
      }],
    },
  })
  assert.equal(report.status, 201)
  const sast = await request.put(forge.baseURL + '/api/ci/sast-report', {
    headers: { Authorization: 'Bearer ' + jobToken }, data: {
      version: '1.187.0',
      paths: { scanned: ['candidate.txt'] },
      errors: [],
      results: [{
        check_id: 'sample.marker',
        path: 'candidate.txt',
        start: { line: 1 },
        extra: { severity: 'WARNING', lines: 'raw scanner snippet omitted from Forge' },
      }],
    },
  })
  assert.equal(sast.status, 201)
  await pipelineLink.click()
  const reports = page.getByRole('region', { name: /依赖漏洞报告|Dependency vulnerability reports/ })
  await assertVisible(reports.getByText(/1 条公告匹配|1 advisory matches/))
  await assertVisible(reports.getByRole('link', { name: 'TEST-2026-001' }))
  await assertVisible(reports.getByText('sample-lib@1.2.3'))
  await eventually(async () => assert.equal(await reports.getByText('raw detail omitted from Forge').count(), 0))

  const staticReports = page.getByRole('region', { name: /静态扫描报告|Static analysis reports/ })
  await assertVisible(staticReports.getByText(/1 条发现|1 findings/))
  await assertVisible(staticReports.getByText('sample.marker'))
  await assertVisible(staticReports.getByText('candidate.txt:1'))
  await eventually(async () => assert.equal(await staticReports.getByText('raw scanner snippet omitted from Forge').count(), 0))

  await page.goto(repo + '/prs/' + number + '?view=checks')
  const sourceRuns = page.getByRole('region', { name: /^源提交运行记录$|^Source commit runs$/ })
  await assertVisible(sourceRuns.getByText(/当前仓库还没有此提交的运行记录|No runs for this commit in this repository/))
  await assertVisible(queue.getByRole('link', { name: /查看验证流水线|View validation pipeline/ }))
  assert.equal((await pipelineLink.attribute('href'))?.split('/').pop(), runID)
  await page.goto(repo + '/prs/' + number)
  await assertVisible(queue.getByRole('region', { name: /静态扫描报告|Static analysis reports/ }))
  await page.getByRole('button', { name: /移出合并队列|Remove from merge queue/ }).click()
  await eventually(async () => assert.match(await queue.getByRole('status', { name: /合并队列状态|Merge queue status/ }).text() ?? '', /已移出队列|Removed from the queue/))
})

test('refresh a fork pull request and queue its current commit', async (context) => {
  const forge = await signIn(webURL, 'admin', adminPassword)
  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  const headers = { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf }
  const owner = 'fork-queue-ui'
  const name = 'fork-example'
  const repo = `${forge.baseURL}/${owner}/${name}`
  const api = `${forge.baseURL}/api/repos/${owner}/${name}`
  const fork = `${forge.baseURL}/api/repos/admin/${name}`
  const workflow = '.forge/workflow.yaml'
  assert.equal((await request.post(forge.baseURL + '/api/orgs', { headers, data: { name: owner } })).status, 201)
  assert.equal((await request.post(forge.baseURL + '/api/repos', { headers, data: { owner, name, is_private: true } })).status, 201)
  assert.equal((await request.post(api + '/init', { headers, data: {} })).status, 201)
  assert.equal((await request.put(api + '/files', { headers, data: {
    branch: 'main', path: workflow, message: 'Set fork validation',
    content: 'on: [merge_queue]\njobs:\n  validate:\n    runs-on: [self-hosted]\n    steps:\n      - run: test -f candidate.txt\n',
  } })).status, 200)
  assert.equal((await request.post(api + '/fork', { headers, data: {} })).status, 201)
  const edit = (content: string) => request.put(fork + '/files', {
    headers, data: { branch: 'main', path: 'candidate.txt', content, message: 'Update candidate' },
  })
  assert.equal((await edit('first proposal\n')).status, 200)
  const created = await request.post(api + '/cross-fork-prs', { headers, data: {
    title: 'Review the fork proposal', source_owner: 'admin', source_name: name, source_branch: 'main', target_branch: 'main',
  } })
  assert.equal(created.status, 201)
  const { number } = created.body as { number: number }
  const pr = `${api}/pulls/${number}`
  const initial = (await request.get(pr + '/diff', { headers })).body as { head_sha: string }
  assert.equal((await edit('second proposal\n')).status, 200)
  assert.equal((await request.put(api + '/merge-queue', { headers, data: { branch: 'main', workflow } })).status, 200)

  await page.goto(forge.baseURL + '/login')
  await page.getByRole('textbox').first().fill('admin')
  await page.locator('input[type="password"]').fill(adminPassword)
  await page.getByRole('button', { name: /^登录$|^Sign in$/i }).click()
  await eventually(() => assert.match(page.url(), /\/repos/))
  await page.goto(repo + '/prs/' + number)
  await page.getByRole('button', { name: /刷新 fork 分支|Refresh fork branch/ }).click()
  await assertVisible(page.getByText(/已刷新 fork 分支|Fork branch refreshed/))
  const refreshed = (await request.get(pr + '/diff', { headers })).body as { head_sha: string }
  assert.notEqual(refreshed.head_sha, initial.head_sha)
  await page.getByRole('button', { name: /加入合并队列|Add to merge queue/ }).click()
  await eventually(async () => assert.partialDeepStrictEqual(await ((await request.get(pr, { headers })).body), {
    merge_queue_entry: { head_sha: refreshed.head_sha },
  }))
  await request.delete(pr + '/merge-queue', { headers }).expect(204)
  await request.put(pr + '/merge-queue', { headers, data: {} }).expect(202)
  await page.reload()
  const queue = page.getByRole('region', { name: /^合并队列$|^Merge queue$/ })
  await assertVisible(queue.getByRole('link', { name: '#' + number, exact: true }))
  await assertVisible(queue.getByText(/已移出队列|Removed from the queue/))
  await request.delete(pr + '/merge-queue', { headers }).expect(204)
})
