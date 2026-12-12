import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { test } from 'node:test'
import { assertVisible, eventually } from '../assertions.ts'
import { openBrowser, type BrowserPage } from '../browser.ts'
import { adminPassword, webURL } from '../config.ts'
import { request, signIn } from '../request.ts'

async function enterRun(page: BrowserPage, cookieJar: string, url: string) {
  await page.context().addCookies(cookieJar.split('; ').map(cookie => {
    const split = cookie.indexOf('=')
    return { name: cookie.slice(0, split), value: cookie.slice(split + 1), url: webURL }
  }))
  await page.goto(url)
}

async function assertProgress(
  page: BrowserPage,
  status: string,
  label: RegExp,
  ended: number,
  total: number,
  badgeColor: 'primary' | 'warning' | 'success' | 'danger',
) {
  const progress = page.getByRole('complementary', { name: /^执行进度$|^Run progress$/ })
  const badge = page.locator(`header [data-status="${status}"] > [data-minerva="badge"]`)
  const completion = new RegExp(`^(?:Jobs finished · ${ended} / ${total}|${ended} / ${total} 个作业已结束)$`)
  await eventually(async () => {
    const activeStage = progress.locator('[data-minerva="steps"] [aria-current="step"]')
    const expectedStage = status === 'queued-external' ? /调度|Scheduling/ : ended === total ? /结果|Result/ : /执行|Execution/
    assert.match(await activeStage.textContent() ?? '', expectedStage)
    assert.equal(await progress.locator('svg path').count() >= 3, true)
    assert.equal(await progress.getByText(completion).visible(), true)
    assert.equal(await progress.getByText(/^已创建$|^Created$/).visible(), true)
    assert.equal(await progress.locator('time[datetime]').first().visible(), true)
    assert.match(await badge.textContent() ?? '', label)
    assert.equal(await badge.attribute('data-color'), badgeColor)
  }, 15_000)
}

async function openAttentionJob(page: BrowserPage, pipeline: number, job: number) {
  const progress = page.getByRole('complementary', { name: /^执行进度$|^Run progress$/ })
  const link = progress.getByRole('link', { name: /^查看作业日志$|^View job log$/i })
  await assertVisible(link)
  const href = await link.attribute('href')
  assert.ok(href)
  const target = new URL(href, page.url())
  assert.equal(target.pathname, new URL(page.url()).pathname)
  assert.equal(target.searchParams.get('job'), String(job))
  assert.equal(target.hash, '#pipeline-job-' + pipeline)
  await link.click()
  await eventually(async () => {
    assert.equal(page.url(), target.href)
    assert.equal(await page.evaluate(() => {
      const inspector = document.getElementById(location.hash.slice(1))
      return inspector?.contains(document.activeElement) ?? false
    }), true)
  })
}

test('a single-job run explains its queue, links to its log, and follows the actual Runner', async context => {
  const { cookieJar, csrf } = await signIn(webURL, 'admin', adminPassword)
  const headers = { Cookie: cookieJar, 'X-CSRF-Token': csrf }
  const name = 'single-run-' + crypto.randomUUID().slice(0, 8)
  const api = webURL + '/api/repos/admin/' + name
  const created = await request.post(webURL + '/api/repos', { headers, data: { name, is_private: true } }).expect(201)
  await request.post(api + '/init', { headers, data: {} }).expect(201)
  await request.put(api + '/files', { headers, data: {
    branch: 'main', path: '.forge/workflow.yaml', message: 'Add the build check',
    content: 'on: [workflow_dispatch]\njobs:\n  build:\n    runs-on: [self-hosted, ubuntu]\n    steps:\n      - run: echo Checking the build\n',
  } }).expect(200)
  const dispatch = await request.post(api + '/pipelines/dispatch', { headers, data: { branch: 'main' } }).expect(200)
  const pipeline = Number(dispatch.body.pipeline_id)
  const runPath = '/pipelines/' + pipeline
  let jobId = 0
  await eventually(async () => {
    const detail = await request.get(api + runPath, { headers }).expect(200)
    const jobs = detail.body.jobs as { id: number; status: string }[]
    assert.equal(jobs.length, 1)
    assert.equal(jobs[0].status, 'queued-external')
    jobId = jobs[0].id
  }, 10_000)
  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  await enterRun(page, cookieJar, webURL + '/admin/' + name + runPath)
  await assertProgress(page, 'queued-external', /^等待 Runner$|^Waiting for runner$/i, 0, 1, 'warning')
  const progress = page.getByRole('complementary', { name: /^执行进度$|^Run progress$/ })
  const queueReason = progress.getByText(/self-hosted.*ubuntu/)
  assert.match(await queueReason.textContent() ?? '', /build.*(?:等待.*领取|queued for a runner)/i)
  const graph = page.getByRole('region', { name: /^执行图$|^Execution graph$/ })
  const node = graph.getByRole('button', { name: 'build', exact: true })
  assert.equal(await node.attribute('data-status'), 'queued-external')
  assert.equal(await node.attribute('aria-current'), 'true')
  assert.equal(await graph.locator('svg path[data-from][data-to]').count(), 0)
  assert.equal(await progress.locator('time[datetime]').count(), 1)
  await node.click()
  await eventually(() => {
    const target = new URL(page.url())
    assert.equal(target.searchParams.get('job'), String(jobId))
    assert.equal(target.hash, '#pipeline-job-' + pipeline)
  })
  assert.equal(await page.getByText(/^等待审批$|^Awaiting approval$/i).count(), 0)
  const details = page.getByRole('region', { name: /^作业详情$|^Job details$/ })
  await assertVisible(details.getByRole('heading', { name: 'build', exact: true }))
  await assertVisible(details.getByText('self-hosted, ubuntu', { exact: true }))
  await assertVisible(details.getByText(/Queued for external runner/i))

  const registration = await request.post(webURL + '/api/runners', { headers, data: {
    name: 'Ubuntu builder', scope: 'repo', repo_id: Number(created.body.id), labels: ['self-hosted', 'ubuntu'],
  } }).expect(201)
  const runnerAuth = { Authorization: 'Bearer ' + String(registration.body.token) }
  const claim = await request.post(webURL + '/api/runners/claim', { headers: runnerAuth }).expect(200)
  assert.equal(claim.body.job.id, jobId)
  await assertProgress(page, 'running', /^运行中$|^Running$/i, 0, 1, 'primary')
  assert.equal(await node.attribute('data-status'), 'running')
  await assertVisible(progress.locator('time[aria-label^="领取时间"], time[aria-label^="Claimed"]'))
  await assertVisible(progress.locator('time[aria-label^="开始时间"], time[aria-label^="Started"]'))
  await assertVisible(progress.getByText(/Ubuntu builder/))
  await assertVisible(details.getByText('Ubuntu builder', { exact: true }))
  await request.post(webURL + '/api/runners/jobs/' + jobId + '/status', {
    headers: { ...runnerAuth, 'X-Job-Token': String(claim.body.token) }, data: { status: 'success', exit_code: 0 },
  }).expect(204)
  await assertProgress(page, 'success', /^成功$|^Success$/i, 1, 1, 'success')
  assert.equal(await node.attribute('data-status'), 'success')
  await assertVisible(progress.locator('time[aria-label^="结束时间"], time[aria-label^="Finished"]'))
  await page.reload()
  await assertVisible(details.getByRole('heading', { name: 'build', exact: true }))
  await assertProgress(page, 'success', /^成功$|^Success$/i, 1, 1, 'success')
})

test('run graph connects the actual parallel jobs and keeps a selected job’s log addressable', async (context) => {
  const { cookieJar, csrf } = await signIn(webURL, 'admin', adminPassword)
  const headers = { Cookie: cookieJar, 'X-CSRF-Token': csrf }
  const name = 'execution-graph-' + Date.now().toString(36)
  const repo = webURL + '/admin/' + name
  const api = webURL + '/api/repos/admin/' + name
  await request.post(webURL + '/api/repos', { headers, data: { name, is_private: true } }).expect(201)
  const worktree = mkdtempSync(join(tmpdir(), 'forge-run-graph-'))
  try {
    const git = (args: string[]) => execFileSync('git', args, { cwd: worktree })
    git(['init', '-qb', 'main'])
    git(['config', 'user.name', 'Forge CI'])
    git(['config', 'user.email', 'ci@example.test'])
    git(['config', 'commit.gpgsign', 'false'])
    mkdirSync(join(worktree, '.forge'))
    writeFileSync(join(worktree, '.forge/workflow.yaml'), [
      'on: [push]', 'jobs:',
      '  lint:', '    strategy:', '      matrix:', '        target: [unit, style]', '    steps:', '      - run: echo Lint validated',
      '  compile:', '    steps:', '      - run: echo Build compiled',
      '  package:', '    needs: [lint, compile]', '    when: manual', '    steps:',
      '      - run: echo Package verification failed && exit 7', '',
    ].join('\n'))
    git(['add', '.forge'])
    git(['commit', '-qm', 'Run independent checks before packaging'])
    const remote = new URL(repo + '.git')
    remote.username = 'admin'
    remote.password = adminPassword
    git(['push', '-q', remote.href, 'main'])
  } finally {
    rmSync(worktree, { recursive: true, force: true })
  }
  let pipeline = 0
  let compile = 0
  let packaging = 0
  await eventually(async () => {
    const list = await request.get(api + '/pipelines', { headers })
    pipeline = (list.body as { id: number }[])[0]?.id
    assert.ok(pipeline)
    const detail = await request.get(api + '/pipelines/' + pipeline, { headers })
    const { jobs } = detail.body as { jobs: { name: string; id: number; status: string }[] }
    compile = jobs.find(job => job.name === 'compile')!.id
    const gate = jobs.find(job => job.name === 'package')
    assert.equal(gate?.status, 'manual_pending')
    packaging = gate.id
  }, 15000)

  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  await enterRun(page, cookieJar, repo + '/pipelines/' + pipeline)
  await assertProgress(page, 'manual_pending', /^待手动触发$|^Awaiting trigger$/i, 3, 4, 'warning')
  const graph = page.getByRole('region', { name: /^执行图$|^Execution graph$/ })
  const details = page.getByRole('region', { name: /^作业详情$|^Job details$/ })
  await assertVisible(graph)
  assert.equal(await graph.locator('svg path[data-from][data-to]').count(), 3)
  assert.equal(await graph.getByRole('button', { name: /lint.*(?:style|unit)/ }).count(), 2)
  await openAttentionJob(page, pipeline, packaging)
  await assertVisible(details.getByRole('heading', { name: 'package', exact: true }))
  const upstream = details.getByRole('group', { name: /^上游作业$|^Upstream jobs$/ })
  assert.equal(await upstream.getByRole('button', { name: /lint.*(?:style|unit)/ }).count(), 2)
  await assertVisible(upstream.getByRole('button', { name: 'compile', exact: true }))
  await upstream.getByRole('button', { name: 'compile', exact: true }).click()
  await eventually(() => assert.equal(new URL(page.url()).searchParams.get('job'), String(compile)))
  await assertVisible(details.getByRole('heading', { name: 'compile', exact: true }))
  await page.reload()
  await assertVisible(details.getByRole('heading', { name: 'compile', exact: true }))
  await assertVisible(details.getByText('Build compiled', { exact: true }))
  await assertVisible(details.getByRole('group', { name: /^下游作业$|^Downstream jobs$/ }).getByRole('button', { name: 'package', exact: true }))
  await page.evaluate(() => window.history.back())
  await assertVisible(details.getByRole('heading', { name: 'package', exact: true }))
  const jobs = page.getByRole('navigation', { name: /^作业$|^Jobs$/ })
  const overview = jobs.getByRole('link', { name: /^运行概览$|^Run overview$/ })
  await overview.click()
  await assertVisible(graph)
  await page.evaluate(() => document.querySelector<HTMLButtonElement>('button[aria-label="compile"][data-status]')?.focus())
  await page.keyboard.press('Enter')
  await assertVisible(details.getByRole('heading', { name: 'compile', exact: true }))
  assert.equal(await jobs.getByRole('link', { name: 'compile', exact: true }).attribute('aria-current'), 'page')
  await jobs.getByRole('link', { name: 'package', exact: true }).click()
  await eventually(() => assert.equal(new URL(page.url()).searchParams.get('job'), String(packaging)))
  await assertVisible(details.getByRole('heading', { name: 'package', exact: true }))
  await details.getByRole('button', { name: /^触发作业$|^Trigger job$/ }).click()
  await assertVisible(details.getByText('Package verification failed', { exact: true }), 15000)
  await assertVisible(details.getByText(/^失败$|^failed$/i), 15000)
  await overview.click()
  await assertProgress(page, 'failure', /^失败$|^Failed$/i, 4, 4, 'danger')
  assert.equal(await graph.getByRole('button', { name: 'package', exact: true }).attribute('data-status'), 'failure')
  const progress = page.getByRole('complementary', { name: /^执行进度$|^Run progress$/ })
  await assertVisible(progress.getByText(/package.*\b7\b/))
  await assertVisible(page.getByRole('button', { name: /^重跑$|^Retry$/ }))
})
