import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { openBrowser } from '../browser.ts'
import { assertVisible, eventually } from '../assertions.ts'
import { request, signIn } from '../request.ts'

test('Anonymous browsing a public repo', async (scenario) => {
  const { baseURL, csrf, cookieJar } = await signIn(webURL, 'admin', adminPassword)
  await request.post(`${baseURL}/api/repos`, {
    headers: {
      'Content-Type': 'application/json',
      'Cookie': cookieJar,
      'X-CSRF-Token': csrf,
    },
    data: { name: 'oss-demo', is_private: false },
  }).expect(201)

  await request.post(baseURL + '/api/repos/admin/oss-demo/init', {
    headers: { Cookie: cookieJar, 'X-CSRF-Token': csrf },
    data: { content: [
      `<picture><source srcset="${baseURL}/favicon.ico"><img src="${baseURL}/favicon.ico" alt="Forge"></picture>`,
      '# Public repository guide',
      '<!-- generated contents -->',
      '[Read setup](#setup)',
      '## Setup',
      'Use `<picture>` for responsive images.',
      '<script type="application/json">{"title":"Setup"}</script>',
    ].join('\n\n') },
  }).expect(201)

  await scenario.test('anonymous user can fetch repo metadata via API (200, not 401)', async () => {
    const r = await request.get(`${baseURL}/api/repos/admin/oss-demo`)
    assert.equal(r.status, 200)
    const body = r.body
    assert.equal(body.name, 'oss-demo')
    assert.equal(body.is_private, false)
    assert.equal(body.can_admin, false)
  })

  await scenario.test('anonymous user gets 401 on a private repo (security still enforced)', async () => {
    await request.post(`${baseURL}/api/repos`, {
      headers: {
        'Content-Type': 'application/json',
        'Cookie': cookieJar,
        'X-CSRF-Token': csrf,
      },
      data: { name: 'private-demo', is_private: true },
    }).expect(201)

    const r = await request.get(`${baseURL}/api/repos/admin/private-demo`)
    assert.equal(r.status, 401)
  })

  await scenario.test('public-repo endpoints return 200 + valid JSON for every public surface', async () => {
    const endpoints = [
      'branches',
      'commits',
      'topics',
      'license',
      'contributors',
      'labels',
      'milestones',
      'pulls',
      'issues',
      'tags',
      'releases',
      'languages',
      'activity',
    ]
    for (const ep of endpoints) {
      const r = await request.get(`${baseURL}/api/repos/admin/oss-demo/${ep}`)
      assert.equal(r.status, 200, `anon ${ep}`)
      const body = r.text
      try {
        JSON.parse(body)
      } catch (_err) {
        throw new Error(`anon ${ep} returned non-JSON body (len ${body.length}): ${body.slice(0, 200)}`)
      }
    }
  })

  await scenario.test('anonymous readers can view the public README', async (context) => {
    const { page, close } = await openBrowser()
    context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))

    await page.goto(baseURL + '/admin/oss-demo')
    await assertVisible(page.getByRole('heading', { name: 'Public repository guide', exact: true }))
    await assertVisible(page.locator('picture source[srcset] + img[alt="Forge"]'))
    assert.equal(await page.getByText(/generated contents/).count(), 0)
    assert.equal(await page.locator('script[type="application/json"]').count(), 0)
    await assertVisible(page.getByText('<picture>', { exact: true }))
    const target = await page.getByRole('heading', { name: 'Setup', exact: true }).attribute('id')
    assert.ok(target)
    await page.getByRole('link', { name: 'Read setup' }).click()
    await eventually(() => assert.equal(new URL(page.url()).hash, '#' + target))
  })

  await scenario.test('repository metadata uses lowercase JSON keys', async () => {
    const r = await request.get(`${baseURL}/api/repos/admin/oss-demo`)
    const body = r.body as Record<string, unknown>
    const offenders = Object.keys(body).filter((k) => /[A-Z]/.test(k))
    assert.deepEqual(offenders, [], `keys with uppercase: ${offenders.join(', ')}`)
  })
})

test('signing in from a public repository preserves its filters and fragment', async context => {
  const { baseURL, csrf, cookieJar } = await signIn(webURL, 'admin', adminPassword)
  const name = 'public-sign-in-' + crypto.randomUUID().slice(0, 8)
  await request.post(baseURL + '/api/repos', {
    headers: { Cookie: cookieJar, 'X-CSRF-Token': csrf },
    data: { name, is_private: false },
  }).expect(201)
  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  const destination = baseURL + '/admin/' + name + '/issues?state=closed#issues'
  await page.goto(destination)
  await assertVisible(page.getByRole('heading', { name: /^(Issues|问题)$/i }))
  await page.getByRole('button', { name: /^登录$|^Sign in$/i }).click()
  await eventually(() => assert.equal(new URL(page.url()).pathname, '/login'))
  await page.getByRole('textbox').first().fill('admin')
  await page.locator('input[type="password"]').fill(adminPassword)
  await page.getByRole('button', { name: /^登录$|^Sign in$/i }).click()
  await eventually(() => assert.equal(page.url(), destination))
  await assertVisible(page.getByRole('heading', { name: /^(Issues|问题)$/i }))
})

test('readers inspect source and runs, writers edit and dispatch, and group admins manage the repository', async (context) => {
  const admin = await signIn(webURL, 'admin', adminPassword)
  const headers = { Cookie: admin.cookieJar, 'X-CSRF-Token': admin.csrf }
  const suffix = crypto.randomUUID().slice(0, 8)
  const username = 'viewer-' + suffix
  const password = crypto.randomUUID()
  const name = 'access-' + suffix
  const group = 'engineering-' + suffix
  const project = '/' + group + '/' + name
  const repository = webURL + '/api/repos' + project
  const destination = webURL + project
  await request.post(webURL + '/api/admin/users', {
    headers, data: { username, email: username + '@example.test', password },
  }).expect(201)
  await request.post(webURL + '/api/orgs', { headers, data: { name: group } }).expect(201)
  await request.post(webURL + '/api/repos', { headers, data: { owner: group, name, is_private: false } }).expect(201)
  const init = await request.post(repository + '/init', { headers, data: { content: '# Verification guide' } })
  assert.ok(init.ok)
  await request.post(repository + '/releases', { headers, data: {
    tag: 'v0.1.0-preview.1', name: 'Preview build', is_prerelease: true,
  } }).expect(201)
  const file = { branch: 'main', path: 'README.md', content: '# Verification guide' }
  const original = await request.get(repository + '/blob/main/README.md', { headers }).expect(200)
  const expected_commit = original.headers['x-forge-commit']
  assert.match(expected_commit ?? '', /^[a-f0-9]{40,64}$/)
  await request.put(repository + '/files', { headers, data: { ...file, create_only: true } }).expect(409)
  await request.put(repository + '/files', { headers, data: { ...file, path: 'guide.md', create_only: true } }).expect(200)
  const stale = { headers, data: { ...file, content: 'Stale revision', expected_commit } }
  await request.put(repository + '/files', stale).expect(409)
  await request.delete(repository + '/files', stale).expect(409)
  const reader = await signIn(webURL, username, password)
  const viewerHeaders = { Cookie: reader.cookieJar, 'X-CSRF-Token': reader.csrf }
  async function assertRepositoryAccess(canWrite: boolean, canAdmin: boolean) {
    const metadata = await request.get(repository, { headers: viewerHeaders }).expect(200)
    assert.partialDeepStrictEqual(metadata.body, { can_write: canWrite, can_admin: canAdmin })
  }
  await assertRepositoryAccess(false, false)
  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  await page.context().addCookies(reader.cookieJar.split('; ').map((pair) => {
    const separator = pair.indexOf('=')
    return { name: pair.slice(0, separator), value: pair.slice(separator + 1), url: webURL }
  }))

  await page.goto(destination + '/blob/main/README.md')
  await assertVisible(page.getByRole('heading', { name: 'Verification guide' }))
  assert.equal(await page.getByRole('link', { name: /^(编辑|Edit)$/ }).count(), 0)
  assert.equal(await page.locator('nav a[href$="/' + name + '/settings"]').count(), 0)
  await page.goto(destination + '/releases')
  await assertVisible(page.getByRole('heading', { name: 'Preview build' }))
  assert.equal(await page.getByRole('button', { name: /^(新建发布|New release|编辑|Edit|删除|Delete)$/ }).count(), 0)
  assert.equal(await page.locator('input[type="file"]').count(), 0)
  await page.goto(destination + '/pipelines')
  await assertVisible(page.getByRole('heading', { name: /^(流水线|Pipelines)$/ }))
  await assertVisible(page.getByText(/暂无运行记录|No workflow runs yet/))
  assert.equal(await page.getByRole('button', { name: /运行工作流|Run workflow/ }).count(), 0)
  assert.equal(await page.getByRole('button', { name: /workflow.yaml/ }).count(), 0)

  await request.post(repository + '/collaborators', { headers, data: { username, perm: 'write' } }).expect(201)
  await assertRepositoryAccess(true, false)
  await page.goto(destination + '/releases')
  await assertVisible(page.getByRole('button', { name: /新建发布|New release/ }))
  await assertVisible(page.getByRole('button', { name: /^(编辑|Edit)$/ }))
  await page.goto(destination + '/pipelines')
  await assertVisible(page.getByRole('button', { name: /运行工作流|Run workflow/ }))
  await page.goto(destination + '/blob/main/README.md')
  await page.getByRole('link', { name: /^(编辑|Edit)$/ }).click()
  await page.locator('.monaco-editor .view-lines').click()
  await page.keyboard.press('End')
  await page.keyboard.type(' updated /group? ready')
  await eventually(async () => {
    const text = await page.locator('.monaco-editor .view-lines').textContent()
    assert.equal(text?.replace(/\u00a0/g, ' ').trim(), '# Verification guide updated /group? ready')
  })
  await page.getByRole('button', { name: /^(提交更改|Commit changes)$/ }).click()
  await assertVisible(page.getByRole('heading', { name: 'Verification guide updated /group? ready' }))
  await page.goto(destination + '/tree/main/')
  await page.getByRole('link', { name: /^(新建文件|New file)$/ }).click()
  await page.locator('input[name="file-path"]').fill('docs/guide.md')
  await page.locator('.monaco-editor .view-lines').click()
  await page.keyboard.type('# Getting started')
  await page.getByRole('button', { name: /^(提交更改|Commit changes)$/ }).click()
  await assertVisible(page.getByRole('heading', { name: 'Getting started' }))
  await page.goto(destination + '/settings')
  await assertVisible(page.getByText(/仓库管理员可以访问此设置|Repository administrator access is required/))
  await page.goto(destination + '/deployments')
  await assertVisible(page.getByText(/尚未配置部署环境|No deployment environments yet/))
  const form = page.getByRole('form', { name: /^(新建环境|New environment)$/ })
  assert.equal(await form.count(), 0)
  await request.post(repository + '/environments', { headers: viewerHeaders, data: { name: 'staging' } }).expect(403)

  await request.post(webURL + '/api/orgs/' + group + '/members', { headers, data: { username, role: 'admin' } }).expect(204)
  await assertRepositoryAccess(true, true)
  await page.reload()
  await assertVisible(form)
  await form.getByRole('textbox', { name: /环境名称|Environment name/ }).fill('staging')
  await form.getByRole('button', { name: /^(创建环境|Create environment)$/ }).click()
  await assertVisible(page.getByText('staging', { exact: true }))
  const navigation = page.getByRole('navigation', { name: /^(仓库导航|Repository navigation)$/ })
  await navigation.getByRole('link', { name: /^(设置|Settings)$/ }).click()
  await assertVisible(page.getByRole('heading', { name: /^(基本设置|General)$/ }))
})
