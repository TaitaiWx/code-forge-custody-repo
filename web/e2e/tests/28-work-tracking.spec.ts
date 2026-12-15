import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { openBrowser } from '../browser.ts'
import { assertVisible } from '../assertions.ts'
import { request, signIn } from '../request.ts'

async function project() {
  const { cookieJar, csrf } = await signIn(webURL, 'admin', adminPassword)
  const headers = { Cookie: cookieJar, 'X-CSRF-Token': csrf }
  const slug = 'planning-' + crypto.randomUUID().slice(0, 10)
  const repo = webURL + '/api/repos/admin/' + slug
  await request.post(webURL + '/api/repos', { headers, data: { name: slug, is_private: false } }).expect(201)
  await request.post(repo + '/issues', { headers, data: { title: 'Prepare release notes' } }).expect(201)
  return { headers, repo, slug }
}

test('cross-project reports respect private issue permissions, dates and withdrawal of time', async () => {
  const { repo, headers, slug } = await project()
  const restricted = slug + '-private'
  const privateRepo = repo + '-private'
  await request.post(webURL + '/api/repos', { headers, data: { name: restricted, is_private: true } }).expect(201)
  await request.post(privateRepo + '/issues', { headers, data: { title: 'Restricted details' } }).expect(201)
  const epic = await request.post(repo + '/epics', { headers, data: { title: 'Ship release' } }).expect(201)
  const links = repo + '/epics/' + epic.body.id + '/issues'
  for (const name of [slug, restricted]) {
    await request.put(links, { headers, data: { name, owner: 'admin', number: 1, linked: true } }).expect(204)
  }
  const issue = privateRepo + '/issues/1'
  await request.put(issue + '/estimate', { headers, data: { minutes: 120 } }).expect(204)
  const log = { minutes: 45, worked_on: '2026-03-12', note: 'Review' }
  await request.post(issue + '/time', { headers, data: log }).expect(204)
  await request.post(issue + '/time', { headers, data: { ...log, minutes: -2 } }).expect(400)
  const report = repo + '/time-report?epic_id=' + epic.body.id
  const summary = (await request.get(report + '&from=2026-03-12&until=2026-03-12', { headers }).expect(200)).body
  assert.partialDeepStrictEqual(summary, { issue_count: 2, spent_minutes: 45, estimate_minutes: 120 })
  assert.deepEqual(summary.contributors, [{ author: 'admin', spent_minutes: 45 }])
  await request.get(report + '&from=2026-03-13&until=2026-03-12', { headers }).expect(400)
  await request.get(report).expect(401)
  const username = slug + '-reader'
  const password = crypto.randomUUID() + 'Az1!'
  await request.post(webURL + '/api/admin/users', {
    headers, data: { username, password, email: username + '@example.test' },
  }).expect(201)
  const reader = await signIn(webURL, username, password)
  const readerHeaders = { Cookie: reader.cookieJar, 'X-CSRF-Token': reader.csrf }
  const visible = await request.get(report, { headers: readerHeaders }).expect(200)
  assert.partialDeepStrictEqual(visible.body, { issue_count: 1, estimate_minutes: 0, spent_minutes: 0 })
  assert.deepEqual(visible.body.contributors, [])
  assert.equal(visible.body.issues.length, 1)
  assert.equal(visible.body.issues[0].name, slug)
  assert.equal(visible.body.issues[0].can_write, false)
  assert.equal(summary.issues[0].can_write, true)
  await request.post(repo + '/issues/1/time', { headers: readerHeaders, data: log }).expect(403)
  await request.post(repo + '/collaborators', { headers, data: { username, perm: 'write' } }).expect(201)
  await request.put(links, { headers: readerHeaders, data: { name: restricted, owner: 'admin', number: 1, linked: false } }).expect(404)
  const entry = (await request.get(issue + '/time', { headers }).expect(200)).body.entries[0]
  await request.delete(issue + '/time/' + entry.id, { headers }).expect(204)
  assert.equal((await request.get(report, { headers })).body.spent_minutes, 0)
})

test('issue details and the epic report reflect saved estimates and logged minutes', async context => {
  const { headers, slug } = await project()
  const { page, close } = await openBrowser({ width: 390, height: 844 })
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  await page.context().addCookies(headers.Cookie.split('; ').map(pair => {
    const index = pair.indexOf('=')
    return { name: pair.slice(0, index), value: pair.slice(index + 1), url: webURL }
  }))
  const list = webURL + '/admin/' + slug + '/issues'
  await page.goto(list + '/1')
  await page.getByRole('button', { name: /工时记录|Time tracking/ }).click()
  await page.getByLabel(/预估工时|Estimate in minutes/).fill('90')
  await page.getByRole('button', { name: /保存预估|Save estimate/ }).click()
  await assertVisible(page.getByText('1h 30m', { exact: true }))
  await page.getByLabel(/实际用时|Minutes spent/).fill('25')
  await page.getByLabel(/备注（仓库读者可见）|Note \(visible/).fill('Docs review')
  await page.getByRole('button', { name: /登记工时|Log time/ }).click()
  await assertVisible(page.getByText('Docs review', { exact: true }))
  await page.goto(list)
  await page.getByRole('button', { name: /Epic 与工时报表|Epics & time report/ }).click()
  await page.getByRole('button', { name: /新建 Epic|New epic/ }).click()
  await page.getByLabel(/Epic 标题|Epic title/).fill('Documentation')
  await page.locator('form').getByRole('button', { name: /^(新建|Create)$/ }).click()
  await page.getByLabel(/关联本仓库|Link an issue/).fill('#1')
  await page.getByRole('button', { name: /^(关联 Issue|Link issue)$/ }).click()
  await assertVisible(page.getByText('@admin · 25m', { exact: true }))
  await page.getByRole('link', { name: /Prepare release notes/ }).click()
  await assertVisible(page.getByRole('link', { name: 'Epic · Documentation' }))
})
