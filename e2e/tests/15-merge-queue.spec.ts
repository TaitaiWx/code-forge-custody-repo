import { execFileSync } from 'node:child_process'
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { test, expect } from './_fixture'

test('require dependency and static analysis reports in a merge queue and view the Runner reports', async ({ page, request, forge }) => {
  const headers = { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf }
  const repo = forge.baseURL + '/admin/merge-queue-ui'
  const api = forge.baseURL + '/api/repos/admin/merge-queue-ui'
  const created = await request.post(forge.baseURL + '/api/repos', {
    headers, data: { name: 'merge-queue-ui', is_private: true },
  })
  expect(created.status()).toBe(201)
  const { id: repoID } = await created.json() as { id: number }
  const checkout = mkdtempSync(join(tmpdir(), 'forge-merge-queue-e2e-'))
  try {
    const git = (args: string[]) => execFileSync('git', args, { cwd: checkout })
    git(['init', '-qb', 'main'])
    git(['config', 'user.name', 'Playwright'])
    git(['config', 'user.email', 'playwright@example.test'])
    git(['config', 'commit.gpgsign', 'false'])
    mkdirSync(join(checkout, '.forge'))
    writeFileSync(join(checkout, '.forge/workflow.yaml'), [
      'on: [merge_queue]', 'jobs:', '  validate:', '    runs-on: [self-hosted]',
      '    steps:', '      - run: test -f candidate.txt', '',
    ].join('\n'))
    git(['add', '.'])
    git(['commit', '-qm', 'Seed validation workflow'])
    git(['switch', '-qc', 'candidate'])
    writeFileSync(join(checkout, 'candidate.txt'), 'candidate\n')
    git(['add', '.'])
    git(['commit', '-qm', 'Add candidate'])
    const remote = new URL(repo + '.git')
    remote.username = 'admin'
    remote.password = 'testpass1234'
    git(['push', '-q', remote.href, 'main', 'candidate'])
  } finally {
    rmSync(checkout, { recursive: true, force: true })
  }
  const pr = await request.post(api + '/pulls', {
    headers, data: { title: 'Validate candidate', source_branch: 'candidate', target_branch: 'main' },
  })
  expect(pr.status()).toBe(201)
  const { number } = await pr.json() as { number: number }

  await page.goto(forge.baseURL + '/login')
  await page.getByRole('textbox').first().fill('admin')
  await page.locator('input[type="password"]').fill('testpass1234')
  await page.getByRole('button', { name: /登录|Sign in/i }).click()
  await expect(page).toHaveURL(/\/repos/)
  const settingsURL = api + '/merge-queue'
  let releaseSettings!: () => void
  const pendingSettings = new Promise<void>((resolve) => { releaseSettings = resolve })
  await page.route(settingsURL, async (route) => {
    await pendingSettings
    await route.continue()
  }, { times: 1 })
  const initialSettingsRequest = page.waitForRequest(settingsURL)
  await page.goto(repo + '/settings')
  const queueSettings = page.getByRole('region', { name: /^合并队列$|^Merge queue$/ })
  const dependencyScanJob = queueSettings.getByLabel(/依赖扫描作业|Dependency scan job/)
  try {
    await initialSettingsRequest
    await expect(dependencyScanJob).toBeHidden()
  } finally {
    releaseSettings()
  }
  await dependencyScanJob.fill('validate')
  await queueSettings.getByLabel(/静态扫描作业|SAST job/).fill('validate')
  await queueSettings.getByRole('button', { name: /^保存$|^Save$/ }).click()
  await expect(queueSettings.getByText('.forge/workflow.yaml', { exact: true })).toBeVisible()
  await expect(queueSettings.getByText(/必需扫描 validate|Required scan validate/)).toBeVisible()
  await expect(queueSettings.getByText(/必需静态扫描 validate|Required SAST job validate/)).toBeVisible()

  await page.goto(repo + '/prs/' + number)
  const queue = page.getByRole('region', { name: /^合并队列$|^Merge queue$/ })
  await expect(page.getByRole('button', { name: /^Merge$/ })).toHaveCount(0)
  await page.getByRole('button', { name: /加入合并队列|Add to merge queue/ }).click()
  const pipelineLink = queue.getByRole('link', { name: /查看验证流水线|View validation pipeline/ })
  await expect(pipelineLink).toBeVisible({ timeout: 15_000 })
  const runner = await request.post(forge.baseURL + '/api/runners', {
    headers, data: { name: 'dependency-report-fixture', scope: 'repo', repo_id: repoID, labels: ['self-hosted'] },
  })
  expect(runner.status()).toBe(201)
  const { token } = await runner.json() as { token: string }
  let jobToken = ''
  await expect.poll(async () => {
    const claim = await request.post(forge.baseURL + '/api/runners/claim', {
      headers: { Authorization: 'Bearer ' + token, 'X-Forge-Merge-Queue': '1' },
    })
    if (claim.status() === 200) {
      jobToken = (await claim.json() as { token: string }).token
    }
    return claim.status()
  }, { timeout: 10_000 }).toBe(200)

  const report = await request.put(forge.baseURL + '/api/ci/dependency-report', {
    headers: { Authorization: 'Bearer ' + jobToken }, data: {
      results: [{
        source: { path: 'package-lock.json' },
        packages: [{
          package: { name: 'fixture-lib', version: '1.2.3', ecosystem: 'npm' },
          vulnerabilities: [{ id: 'TEST-2026-001', details: 'raw detail omitted from Forge' }],
        }],
      }],
    },
  })
  expect(report.status()).toBe(201)
  const sast = await request.put(forge.baseURL + '/api/ci/sast-report', {
    headers: { Authorization: 'Bearer ' + jobToken }, data: {
      version: '1.187.0',
      paths: { scanned: ['candidate.txt'] },
      errors: [],
      results: [{
        check_id: 'fixture.marker',
        path: 'candidate.txt',
        start: { line: 1 },
        extra: { severity: 'WARNING', lines: 'raw scanner snippet omitted from Forge' },
      }],
    },
  })
  expect(sast.status()).toBe(201)
  await pipelineLink.click()
  const reports = page.getByRole('region', { name: /依赖漏洞报告|Dependency vulnerability reports/ })
  await reports.getByText(/1 条公告匹配|1 advisory matches/).click()
  await expect(reports.getByRole('link', { name: 'TEST-2026-001' })).toBeVisible()
  await expect(reports.getByText('fixture-lib@1.2.3')).toBeVisible()
  await expect(reports.getByText('raw detail omitted from Forge')).toHaveCount(0)

  const staticReports = page.getByRole('region', { name: /静态扫描报告|Static analysis reports/ })
  await staticReports.getByText(/1 条发现|1 findings/).click()
  await expect(staticReports.getByText('fixture.marker')).toBeVisible()
  await expect(staticReports.getByText('candidate.txt:1')).toBeVisible()
  await expect(staticReports.getByText('raw scanner snippet omitted from Forge')).toHaveCount(0)

  await page.goto(repo + '/prs/' + number)
  await expect(queue.getByRole('region', { name: /静态扫描报告|Static analysis reports/ })).toBeVisible()
  await page.getByRole('button', { name: /移出合并队列|Remove from merge queue/ }).click()
  await expect(queue.getByRole('status')).toHaveText(/已移出队列|Removed from the queue/)
})

test('refresh a fork pull request and queue its current commit', async ({ page, request, forge }) => {
  const headers = { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf }
  const owner = 'fork-queue-ui'
  const name = 'fork-example'
  const repo = `${forge.baseURL}/${owner}/${name}`
  const api = `${forge.baseURL}/api/repos/${owner}/${name}`
  const fork = `${forge.baseURL}/api/repos/admin/${name}`
  const workflow = '.forge/workflow.yaml'
  expect((await request.post(forge.baseURL + '/api/orgs', { headers, data: { name: owner } })).status()).toBe(201)
  expect((await request.post(forge.baseURL + '/api/repos', { headers, data: { owner, name, is_private: true } })).status()).toBe(201)
  expect((await request.post(api + '/init', { headers, data: {} })).status()).toBe(201)
  expect((await request.put(api + '/files', { headers, data: {
    branch: 'main', path: workflow, message: 'Set fork validation',
    content: 'on: [merge_queue]\njobs:\n  validate:\n    runs-on: [self-hosted]\n    steps:\n      - run: test -f candidate.txt\n',
  } })).status()).toBe(200)
  expect((await request.post(api + '/fork', { headers, data: {} })).status()).toBe(201)
  const edit = (content: string) => request.put(fork + '/files', {
    headers, data: { branch: 'main', path: 'candidate.txt', content, message: 'Update candidate' },
  })
  expect((await edit('first proposal\n')).status()).toBe(200)
  const created = await request.post(api + '/cross-fork-prs', { headers, data: {
    title: 'Review the fork proposal', source_owner: 'admin', source_name: name, source_branch: 'main', target_branch: 'main',
  } })
  expect(created.status()).toBe(201)
  const { number } = await created.json() as { number: number }
  const pr = `${api}/pulls/${number}`
  const initial = await (await request.get(pr + '/diff', { headers })).json() as { head_sha: string }
  expect((await edit('second proposal\n')).status()).toBe(200)
  expect((await request.put(api + '/merge-queue', { headers, data: { branch: 'main', workflow } })).status()).toBe(200)

  await page.goto(forge.baseURL + '/login')
  await page.getByRole('textbox').first().fill('admin')
  await page.locator('input[type="password"]').fill('testpass1234')
  await page.getByRole('button', { name: /登录|Sign in/i }).click()
  await expect(page).toHaveURL(/\/repos/)
  await page.goto(repo + '/prs/' + number)
  await page.getByRole('button', { name: /刷新 fork 分支|Refresh fork branch/ }).click()
  await expect(page.getByText(/已刷新 fork 分支|Fork branch refreshed/)).toBeVisible()
  const refreshed = await (await request.get(pr + '/diff', { headers })).json() as { head_sha: string }
  expect(refreshed.head_sha).not.toBe(initial.head_sha)
  await page.getByRole('button', { name: /加入合并队列|Add to merge queue/ }).click()
  await expect.poll(async () => (await request.get(pr, { headers })).json()).toMatchObject({
    merge_queue_entry: { head_sha: refreshed.head_sha },
  })
  await expect.poll(async () => (await request.delete(pr + '/merge-queue', { headers })).status()).toBe(204)
})
