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

  await scenario.test('visitors can browse public repositories from the homepage', async (context) => {
    const { page, close } = await openBrowser()
    context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
    await page.goto(baseURL)
    await page.getByRole('main').getByRole('link', { name: /浏览公开仓库|Browse repositories/i }).click()
    const publicRepo = page.getByRole('link', { name: /oss-demo/ })
    await assertVisible(publicRepo)
    assert.equal(new URL(page.url()).pathname, '/discover')
    assert.equal(await page.getByText(/private-demo/).count(), 0)
    await publicRepo.click()
    await eventually(() => assert.equal(new URL(page.url()).pathname, '/admin/oss-demo'))
  })

  await scenario.test('anonymous browser visit to a public repo page renders without errors', async (context) => {
    const { page, close } = await openBrowser()
    context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
    const errors: string[] = []
    page.on('console', (msg) => {
      if (msg.type() === 'error') errors.push(msg.text())
    })
    page.on('pageerror', (err) => errors.push(err.message))

    await page.goto(`${baseURL}/admin/oss-demo`)
    await page.waitForNetworkIdle()

    const html = await page.content()
    assert.ok(html.toLowerCase().includes('oss-demo'))

    // Anonymous viewers can receive a 401 from background requests for account data.
    const fatal = errors.filter((e) => {
      if (/Failed to load resource:.*status of 401/i.test(e)) return false
      return /Uncaught|TypeError|ReferenceError|Failed to fetch/i.test(e)
    })
    assert.deepEqual(fatal, [], fatal.join('\n'))
  })

  await scenario.test('repository metadata uses lowercase JSON keys', async () => {
    const r = await request.get(`${baseURL}/api/repos/admin/oss-demo`)
    const body = r.body as Record<string, unknown>
    const offenders = Object.keys(body).filter((k) => /[A-Z]/.test(k))
    assert.deepEqual(offenders, [], `keys with uppercase: ${offenders.join(', ')}`)
  })
})

test('signed-out links to repository creation flows and site tools return to the requested page after sign-in', async (context) => {
  const { page, close } = await openBrowser()
  context.after(() => close('passed' in context && context.passed === false ? context.name : undefined))
  for (const path of ['/admin/oss-demo/prs/new', '/admin/oss-demo/prs/from-fork', '/admin/oss-demo/issues/new', '/admin/audit']) {
    await page.goto(webURL + path)
    await assertVisible(page.getByRole('button', { name: /^登录$|^Sign in$/i }))
    assert.equal(new URL(page.url()).pathname, '/login')
  }
  await page.getByRole('textbox').first().fill('admin')
  await page.locator('input[type="password"]').fill(adminPassword)
  await page.getByRole('button', { name: /^登录$|^Sign in$/i }).click()
  await eventually(() => assert.equal(new URL(page.url()).pathname, '/admin/audit'))
  await assertVisible(page.getByRole('heading', { name: /^审计日志$|^Audit log$/ }))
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

  await context.test('switching theme recolors the repository panels and keeps the sidebar legible', async () => {
    await page.goto(destination)
    await assertVisible(page.getByRole('region', { name: /^(Commit runs|提交运行记录)$/i }))
    const surfaces = () => page.evaluate(() => {
      function style(selector: string) {
        const element = document.querySelector(selector)
        if (!element) throw Error('Missing repository surface ' + selector)
        return getComputedStyle(element)
      }
      function token(style: CSSStyleDeclaration, name: string) {
        const swatch = document.createElement('span').style
        swatch.color = style.getPropertyValue(name).trim()
        return swatch.color
      }
      const files = style('section[aria-label="Files"], section[aria-label="文件"]')
      const runs = style('section[aria-label="Commit runs"], section[aria-label="提交运行记录"]')
      const sidebar = style('[data-minerva="app-shell"][data-part="sidebar"]')
      return {
        light: document.documentElement.classList.contains('light'),
        files: files.backgroundColor, runs: runs.backgroundColor, panelToken: token(files, '--surface-color'),
        sidebar: sidebar.backgroundColor, sidebarToken: token(sidebar, '--forge-sidebar-surface'), sidebarText: sidebar.color,
      }
    })
    function luminance(rgb: string) {
      const match = /^rgb\((\d+), (\d+), (\d+)\)$/.exec(rgb)
      assert.ok(match, 'Expected an opaque sRGB color, got ' + rgb)
      const [r, g, b] = match.slice(1).map(component => {
        const value = Number(component) / 255
        return value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4
      })
      return r * 0.2126 + g * 0.7152 + b * 0.0722
    }
    function assertPalette(palette: Awaited<ReturnType<typeof surfaces>>) {
      assert.equal(palette.files, palette.panelToken)
      assert.equal(palette.runs, palette.panelToken)
      assert.equal(palette.sidebar, palette.sidebarToken)
      assert.notEqual(palette.files, palette.sidebar)
      const contrast = (luminance(palette.sidebarText) + 0.05) / (luminance(palette.sidebar) + 0.05)
      assert.ok(contrast >= 4.5, 'Sidebar text contrast ratio: ' + contrast)
    }
    const before = await surfaces()
    assertPalette(before)
    await page.getByRole('button', { name: username, exact: true }).click()
    await page.getByRole('menuitem', { name: /深色模式|浅色模式|Dark mode|Light mode/i }).click()
    await eventually(async () => {
      const after = await surfaces()
      assert.notEqual(after.light, before.light)
      assertPalette(after)
      assert.notEqual(after.files, before.files)
      assert.equal(after.sidebar, before.sidebar)
    })
  })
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
  await assertVisible(page.getByRole('link', { name: /^(编辑|Edit)$/ }))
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
