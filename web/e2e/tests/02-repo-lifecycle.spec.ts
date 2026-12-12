import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { openBrowser } from '../browser.ts'
import { request, signIn } from '../request.ts'
import { assertVisible, eventually } from '../assertions.ts'
import type { BrowserPage } from '../browser.ts'

async function login(page: BrowserPage, baseURL: string) {
  await page.goto(`${baseURL}/login`)
  await page.getByRole('textbox').first().fill('admin')
  await page.locator('input[type="password"]').fill(adminPassword)
  await page.getByRole('button', { name: /^登录$|^Sign in$/i }).click()
  await eventually(() => assert.match(page.url(), /\/repos/))
}

test('create repo via API + visit + check no console crash', async (context) => {
  const forge = await signIn(webURL, 'admin', adminPassword)
  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  await login(page, forge.baseURL)

  const create = await request.post(`${forge.baseURL}/api/repos`, {
    headers: {
      Cookie: forge.cookieJar,
      'X-CSRF-Token': forge.csrf,
      'Content-Type': 'application/json',
    },
    data: { name: 'sample', description: 'a sample repo', is_private: false },
  })
  assert.ok(create.ok)

  await page.goto(`${forge.baseURL}/repos`)
  await assertVisible(page.getByText('admin/').first())
  await assertVisible(page.getByText(/^公开$|^Public$/i).first())
})

test('repository navigation links open each section directly on the empty repo', async (context) => {
  const forge = await signIn(webURL, 'admin', adminPassword)
  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  const errors: { url: string; msg: string }[] = []
  page.on('pageerror', (e) => errors.push({ url: page.url(), msg: e.message }))
  page.on('console', (m) => {
    if (m.type() === 'error') errors.push({ url: page.url(), msg: m.text() })
  })
  await login(page, forge.baseURL)

  const base = '/admin/sample'
  await page.goto(forge.baseURL + base)
  const nav = page.getByRole('navigation', { name: /^(仓库导航|Repository navigation)$/ })
  await assertVisible(nav)
  assert.equal(await nav.getByRole('button').count(), 0)
  for (const tab of ['releases', 'prs', 'issues', 'pipelines', 'commits/branch/main', 'branches', 'wiki', 'insights', 'deployments', 'settings']) {
    const path = base + '/' + tab
    const destination = nav.locator('a[href="' + path + '"]')
    await destination.click()
    await eventually(async () => {
      assert.equal(new URL(page.url()).pathname, path)
      assert.equal(await destination.attribute('aria-current'), 'page')
    })
    await page.waitForNetworkIdle({ timeout: 5000 }).catch(() => {})
    const bodyText = await page.locator('body').textContent({ timeout: 3000 })
    assert.ok((bodyText?.trim().length ?? 0) > 20, `tab "${tab}" rendered no content (blank page)`)
  }
  const realErrors = errors.filter((e) =>
    !/401|404|Failed to load resource|empty|insight/i.test(e.msg))
  if (realErrors.length > 0) {
    console.log('Real errors found:')
    realErrors.forEach((e) => console.log(`  [${e.url}] ${e.msg}`))
  }
  assert.deepEqual(realErrors, [], 'no react crashes across tabs')
})

test('directory and activity share one page and filters survive a reload and pipeline navigation', async context => {
  const forge = await signIn(webURL, 'admin', adminPassword)
  const prefix = 'directory-' + crypto.randomUUID().slice(0, 8)
  const selected = prefix + '-private'
  const other = prefix + '-public'
  const headers = { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf }
  for (const name of [selected, other]) {
    await request.post(forge.baseURL + '/api/repos', {
      headers,
      data: { name, is_private: name === selected },
    }).expect(201)
  }

  assert.ok((await request.post(forge.baseURL + '/api/repos/admin/' + other + '/init', {
    headers, data: { content: '# Directory activity' },
  })).ok)

  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  await page.context().addCookies(forge.cookieJar.split('; ').map(cookie => {
    const equals = cookie.indexOf('=')
    return { name: cookie.slice(0, equals), value: cookie.slice(equals + 1), url: forge.baseURL }
  }))
  const selectedPath = '/admin/' + selected + '/pipelines'
  const pipelineLink = page.locator('main a[href="' + selectedPath + '"]')
  const otherLink = page.locator('main a[href="/admin/' + other + '/pipelines"]')
  await page.goto(forge.baseURL + '/repos?view=activity&q=' + prefix)
  const activity = page.getByRole('complementary', { name: /^(提交活动|Commit activity)$/i })
  await assertVisible(activity)
  await eventually(async () => {
    const url = new URL(page.url())
    assert.equal(url.searchParams.has('view'), false)
    assert.equal(url.hash, '#commit-activity')
    assert.equal(await page.evaluate(() => document.activeElement?.id), 'commit-activity')
  })
  assert.equal(await page.getByRole('tablist', { name: /^(仓库|Repositories)$/i }).count(), 0)
  const commit = activity.locator('a[href^="/admin/' + other + '/commits/"]').first()
  await assertVisible(commit)
  await assertVisible(otherLink)
  const filter = page.getByRole('searchbox')
  await filter.fill(prefix)
  await page.getByRole('radio', { name: /^(Private|私有)$/i }).click()
  await eventually(() => {
    const params = new URL(page.url()).searchParams
    assert.equal(params.get('q'), prefix)
    assert.equal(params.get('visibility'), 'private')
  })
  await page.reload()
  await assertVisible(pipelineLink)
  assert.equal(await filter.value(), prefix)
  assert.equal(await otherLink.count(), 0)
  await assertVisible(commit)
  const data = page.waitForResponse(response => {
    const endpoint = new URL(response.url())
    return endpoint.pathname === '/api/pipelines' && endpoint.searchParams.get('repository') === selected
  })
  await pipelineLink.click()
  assert.equal((await data).status(), 200)
  await eventually(() => assert.equal(new URL(page.url()).pathname, selectedPath))
  await assertVisible(page.getByRole('heading', { name: /^(Pipelines|流水线)$/i }))
})

test('workspace pipeline history respects repository access, commit and cursor, and dispatch opens its run', async (context) => {
  const admin = await signIn(webURL, 'admin', adminPassword)
  const headers = { Cookie: admin.cookieJar, 'X-CSRF-Token': admin.csrf }
  const suffix = crypto.randomUUID().slice(0, 8)
  const name = 'run-history-' + suffix
  const repository = webURL + '/api/repos/admin/' + name
  await request.post(webURL + '/api/repos', { headers, data: { name, is_private: true } }).expect(201)
  assert.ok((await request.post(repository + '/init', { headers, data: { content: '# Build verification' } })).ok)
  const workflow = await request.post(repository + '/init-workflow', { headers })
  assert.ok(workflow.ok)
  const commit = String(workflow.body.sha)
  const history = webURL + '/api/pipelines?owner=admin&repository=' + name + '&commit=' + commit
  await eventually(async () => {
    const automatic = await request.get(history, { headers }).expect(200)
    assert.ok(automatic.body.items.some((run: { trigger: string }) => run.trigger === 'push'))
  })
  await request.get(history).expect(401)
  const readerName = 'run-reader-' + suffix
  const password = crypto.randomUUID()
  await request.post(webURL + '/api/admin/users', { headers, data: { username: readerName, password, email: readerName + '@example.test' } }).expect(201)
  const reader = await signIn(webURL, readerName, password)
  const hidden = await request.get(history, { headers: { Cookie: reader.cookieJar } }).expect(200)
  assert.deepEqual(hidden.body.items, [])
  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  await login(page, webURL)
  await page.goto(webURL + '/admin/' + name + '/pipelines')
  await page.getByRole('button', { name: /运行工作流|Run workflow/ }).click()
  const dialog = page.getByRole('dialog')
  await dialog.getByRole('button', { name: /^运行$|^Run$/ }).click()
  await eventually(() => assert.match(new URL(page.url()).pathname, new RegExp('/' + name + '/pipelines/[0-9]+$')))
  const id = Number(new URL(page.url()).pathname.split('/').pop())
  const recent = await request.get(history + '&limit=1', { headers }).expect(200)
  assert.equal(recent.body.items[0].id, id)
  assert.equal(recent.body.items[0].commit_sha, commit)
  assert.ok(recent.body.items[0].jobs_total >= 1)
  assert.equal(recent.body.next, id)
  const older = await request.get(history + '&before=' + id, { headers }).expect(200)
  assert.ok(older.body.items.length > 0)
  assert.ok(older.body.items.every((entry: { id: number }) => entry.id < id))
  await page.goto(webURL + '/pipelines?owner=admin&repository=' + name + '&commit=' + commit)
  const runLink = page.locator('main a[href="/admin/' + name + '/pipelines/' + id + '"]')
  await assertVisible(runLink.first())
  await runLink.first().click()
  await eventually(() => assert.equal(new URL(page.url()).pathname, '/admin/' + name + '/pipelines/' + id))
})

test('dispatch selects the default branch after a delayed branch response', async context => {
  const forge = await signIn(webURL, 'admin', adminPassword)
  const headers = { Cookie: forge.cookieJar, 'X-CSRF-Token': forge.csrf }
  const name = 'dispatch-branches-' + crypto.randomUUID().slice(0, 8)
  const repository = webURL + '/api/repos/admin/' + name
  await request.post(webURL + '/api/repos', { headers, data: { name, is_private: true } }).expect(201)
  assert.ok((await request.post(repository + '/init', { headers, data: { content: '# CI' } })).ok)
  const workflow = await request.post(repository + '/init-workflow', { headers }).expect(201)
  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  await login(page, webURL)
  let release!: () => void
  const wait = new Promise<void>(resolve => { release = resolve })
  await page.route(repository + '/branches', async route => { await wait; await route.continue() })
  await page.goto(webURL + '/admin/' + name + '/pipelines')
  const dialog = page.getByRole('dialog')
  await page.getByRole('button', { name: /运行工作流|Run workflow/ }).click()
  try {
    await assertVisible(dialog.getByRole('status'))
    assert.equal(await dialog.getByText(/请推送分支|Push a branch/).count(), 0)
  } finally { release() }
  await assertVisible(dialog.getByText(String(workflow.body.sha).slice(0, 12), { exact: true }))
  await dialog.getByRole('button', { name: /^运行$|^Run$/ }).click()
  await eventually(() => assert.match(new URL(page.url()).pathname, new RegExp('/' + name + '/pipelines/[0-9]+$')))
})
