import assert from 'node:assert/strict'
import { randomUUID } from 'node:crypto'
import { test } from 'node:test'
import { assertVisible, eventually } from '../assertions.ts'
import { openBrowser } from '../browser.ts'
import { adminPassword, webURL } from '../config.ts'
import { request, signIn } from '../request.ts'

type GroupReference = { id: number; name: string; parent_id?: number }
type GroupResponse = {
  org: GroupReference
  repos: { id: number; name: string; owner: string; org_id: number }[]
  permissions: Record<string, boolean>
}

test('groups expose their own visible projects, nested namespaces and permitted actions', async (context) => {
  const suffix = randomUUID().slice(0, 8)
  const group = 'product-' + suffix
  const child = group + '/platform'
  const actor = 'developer-' + suffix
  const password = 'Test-' + randomUUID()
  const orgURL = (path: string) => webURL + '/api/orgs/' + encodeURIComponent(path)
  const admin = await signIn(webURL, 'admin', adminPassword)
  const headers = { Cookie: admin.cookieJar, 'X-CSRF-Token': admin.csrf }
  await request.post(webURL + '/api/admin/users', {
    headers, data: { username: actor, email: actor + '@example.test', password },
  }).expect(201)
  const developer = await signIn(webURL, actor, password)
  const readerHeaders = { Cookie: developer.cookieJar, 'X-CSRF-Token': developer.csrf }
  async function details(path: string, credentials = readerHeaders): Promise<GroupResponse> {
    return (await request.get(orgURL(path), { headers: credentials }).expect(200)).body
  }
  await request.post(webURL + '/api/orgs', { headers, data: { name: group } }).expect(201)
  await request.post(webURL + '/api/groups/subgroups', {
    headers, data: { parent_path: group, name: 'platform' },
  }).expect(201)
  for (const [owner, name, isPrivate] of [[group, 'api', true], [group, 'handbook', false], [child, 'worker', false]] as const) {
    await request.post(webURL + '/api/repos', { headers, data: { owner, name, is_private: isPrivate } }).expect(201)
  }
  const ownerView = await details(group, headers)
  assert.deepEqual(ownerView.repos.map(repo => repo.name).sort(), ['api', 'handbook'])
  assert.ok(ownerView.repos.every(repo => repo.owner === group && repo.org_id === ownerView.org.id))
  assert.deepEqual(ownerView.permissions, {
    create_repository: true, create_subgroup: true, manage_members: true, read_governance: true,
  })
  const visitorView = await details(group)
  assert.deepEqual(visitorView.repos.map(repo => repo.name), ['handbook'])
  assert.deepEqual(visitorView.permissions, {
    create_repository: false, create_subgroup: false, manage_members: false, read_governance: false,
  })
  const childView = await details(child, headers)
  assert.equal(childView.org.parent_id, ownerView.org.id)
  assert.deepEqual(childView.repos.map(repo => repo.name), ['worker'])
  const mine = (await request.get(webURL + '/api/my/orgs', { headers }).expect(200)).body as GroupReference[]
  assert.equal(mine.find(org => org.name === child)?.parent_id, ownerView.org.id)

  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  async function setSession(cookieJar: string) {
    await page.context().addCookies(cookieJar.split('; ').map(pair => {
      const separator = pair.indexOf('=')
      return { name: pair.slice(0, separator), value: pair.slice(separator + 1), url: webURL }
    }))
  }
  const main = page.getByRole('main')
  const projects = main.getByRole('region', { name: /^(项目仓库|Project repositories)$/ })
  const members = main.getByRole('link', { name: /^(成员|Members)$/ })
  const settings = main.getByRole('link', { name: /^(设置|Settings)$/ })
  const groupPage = webURL + '/orgs/' + group
  await setSession(developer.cookieJar)
  await page.goto(groupPage + '?view=settings&section=storage')
  await assertVisible(projects)
  await eventually(() => assert.equal(page.url(), groupPage))
  assert.equal(await settings.count(), 0)
  assert.equal(await projects.locator('a[href="/' + group + '/api"]').count(), 0)
  await assertVisible(projects.locator('a[href="/' + group + '/handbook"]'))

  await request.post(orgURL(group) + '/members', { headers, data: { username: actor, role: 'member' } }).expect(204)
  const policy = (await request.get(orgURL(group) + '/policy', { headers }).expect(200)).body
  for (const allowCreation of [true, false]) {
    await request.put(orgURL(group) + '/policy', { headers, data: { ...policy, allow_repo_creation: allowCreation } }).expect(204)
    assert.equal((await details(group)).permissions.create_repository, allowCreation)
  }
  await request.post(orgURL(group) + '/members', { headers, data: { username: actor, role: 'admin' } }).expect(204)
  assert.equal((await details(group)).permissions.create_repository, true)
  assert.deepEqual((await details(child)).permissions, {
    create_repository: false, create_subgroup: true, manage_members: false, read_governance: true,
  })

  await setSession(admin.cookieJar)
  await page.goto(groupPage)
  await assertVisible(projects)
  const projectsLink = main.getByRole('link', { name: /^(项目|Projects)$/ })
  assert.equal(await projectsLink.attribute('aria-current'), 'page')
  assert.equal(await main.getByRole('region', { name: /^(CI 容量|CI capacity)$/ }).count(), 0)
  await members.click()
  await assertVisible(main.getByRole('link', { name: new RegExp(actor) }))
  await page.reload()
  await assertVisible(members)
  assert.equal(await members.attribute('aria-current'), 'page')
  assert.equal(await projects.count(), 0)
  await settings.click()
  await assertVisible(main.getByRole('region', { name: /^(CI 容量|CI capacity)$/ }))
  await page.evaluate(() => history.back())
  await eventually(async () => assert.equal(await members.attribute('aria-current'), 'page'))
  await page.evaluate(() => history.back())
  await assertVisible(projects)
  const subgroups = main.getByRole('region', { name: /^(子群组|Subgroups)$/i })
  const childLink = subgroups.getByRole('link', { name: 'platform', exact: true })
  assert.equal(await childLink.attribute('href'), '/orgs/' + encodeURIComponent(child))
  await childLink.click()
  const projectPath = '/' + encodeURIComponent(child) + '/worker'
  await assertVisible(projects.locator('a[href="' + projectPath + '/pipelines"]'))
  await projects.locator('a[href="' + projectPath + '"]').click()
  const back = page.locator('h1 a[href="/orgs/' + encodeURIComponent(child) + '"]')
  await assertVisible(back)
  await back.click()
  await page.getByRole('button', { name: /^(新建仓库|New repository)$/i }).click()
  await eventually(() => assert.equal(new URL(page.url()).searchParams.get('owner'), child))

  await page.goto(webURL + '/account?tab=credentials&kind=token')
  const create = main.getByRole('button', { name: /^(创建令牌|Create token)$/ })
  await create.click()
  await main.locator('form input[required]:not([type="number"])').fill('subgroup-checkout')
  await main.getByText(/仅允许拉取指定仓库|Read Git and LFS from a single repository/).click()
  await main.locator('input[placeholder="owner/repo"]').fill(child + '/worker')
  const issued = page.waitForResponse(response =>
    response.url() === webURL + '/api/user/tokens' && response.request().method() === 'POST')
  await create.click()
  assert.equal((await issued).status(), 201)
  const tokens = (await request.get(webURL + '/api/user/tokens', { headers }).expect(200)).body
  const token = tokens.find((item: { name: string }) => item.name === 'subgroup-checkout')
  assert.equal(token.scopes, 'git:read:' + childView.repos[0].id)
  await request.delete(webURL + '/api/user/tokens/' + token.id, { headers }).expect(204)
})
