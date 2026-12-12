import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { openBrowser } from '../browser.ts'
import { request, signIn } from '../request.ts'
import { assertVisible, eventually } from '../assertions.ts'

test('branch and commit pages link to the run and history for their revision', async (context) => {
  const forge = await signIn(webURL, 'admin', adminPassword)
  const headers = { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf }
  const name = 'revision-runs-' + crypto.randomUUID().slice(0, 8)
  const repo = '/admin/' + name
  const api = webURL + '/api/repos' + repo
  await request.post(webURL + '/api/repos', { headers, data: { name, is_private: true } }).expect(201)
  await request.post(api + '/init', { headers, data: { content: '# Revision build' } }).expect(201)
  const workflow = await request.post(api + '/init-workflow', { headers }).expect(201)
  const revision = String(workflow.body.sha)
  const filters = new URLSearchParams({ owner: 'admin', repository: name, commit: revision })
  let runId: number
  await eventually(async () => {
    const history = await request.get(webURL + '/api/pipelines?' + filters, { headers }).expect(200)
    const runs = history.body.items as { id: number; commit_sha: string; trigger: string; status: string }[]
    const push = runs.find(run => run.trigger === 'push' && run.commit_sha === revision)
    assert.ok(push)
    assert.equal(push.status, 'success')
    runId = push.id
  }, 30_000)

  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  await page.context().addCookies(forge.cookieJar.split('; ').map(cookie => {
    const equals = cookie.indexOf('=')
    return { name: cookie.slice(0, equals), value: cookie.slice(equals + 1), url: webURL }
  }))
  const revisionRuns = page.getByRole('region', { name: /^提交运行记录$|^Commit runs$/ })
  const run = revisionRuns.getByRole('link', { name: /#\d+/ }).first()
  for (const route of ['/tree/main', '/commits/' + revision]) {
    await page.goto(webURL + repo + route)
    await assertVisible(revisionRuns)
    await eventually(async () => assert.equal(await run.attribute('href'), repo + '/pipelines/' + runId))
    const history = revisionRuns.getByRole('link', { name: /查看全部运行|View all runs/ })
    const url = new URL(await history.attribute('href') ?? '', webURL)
    assert.equal(url.pathname, '/pipelines')
    assert.deepEqual(Object.fromEntries(url.searchParams), Object.fromEntries(filters))
  }
  await run.click()
  await eventually(() => assert.equal(new URL(page.url()).pathname, repo + '/pipelines/' + runId))
})
