import assert from 'node:assert/strict'
import { test } from 'node:test'
import { eventually } from '../assertions.ts'
import { adminPassword, webURL } from '../config.ts'
import { request, signIn } from '../request.ts'

test('deployments lifecycle: auto + manual-approval', async () => {
  const forge = await signIn(webURL, 'admin', adminPassword)
  const headers = {
    Cookie: forge.cookieJar,
    'X-CSRF-Token': forge.csrf,
    'Content-Type': 'application/json',
  }
  await request.post(`${forge.baseURL}/api/repos`, {
    headers, data: { name: 'deploys-e2e', is_private: false },
  })

  await request.post(`${forge.baseURL}/api/repos/admin/deploys-e2e/environments`, {
    headers, data: { name: 'staging', require_approval: false },
  })
  const environments = forge.baseURL + '/api/repos/admin/deploys-e2e/environments'
  await request.post(environments, {
    headers, data: { name: 'production', require_approval: true },
  }).expect(200)
  await request.post(environments, {
    headers, data: { name: 'production', description: 'Production delivery', require_approval: true },
  }).expect(200)
  const configured = await request.get(environments, { headers }).expect(200)
  assert.ok((configured.body as { environment: { name: string; description: string; require_approval: boolean } }[])
    .some(({ environment }) => environment.name === 'production' && environment.description === 'Production delivery' && environment.require_approval))

  let r = await request.post(
    `${forge.baseURL}/api/repos/admin/deploys-e2e/environments/staging/deployments`,
    { headers, data: { commit_sha: '0000000000000000000000000000000000000001', branch: 'main' } },
  )
  assert.ok(r.ok)
  let d = r.body as { state: string; id: number; approved_by_name?: string; log_url?: string }
  const stagingID = d.id
  assert.equal(d.state, 'in_progress')

  r = await request.post(
    `${forge.baseURL}/api/repos/admin/deploys-e2e/environments/production/deployments`,
    { headers, data: { commit_sha: '0000000000000000000000000000000000000001', branch: 'main' } },
  )
  assert.ok(r.ok)
  d = r.body
  assert.equal(d.state, 'pending')
  const prodID = d.id
  const production = environments + '/production'
  const concurrent = { headers, data: { commit_sha: '0000000000000000000000000000000000000002', branch: 'main' } }
  await request.post(production + '/deployments', concurrent).expect(409)
  await request.delete(production, { headers }).expect(409)
  const history = forge.baseURL + '/api/repos/admin/deploys-e2e/deployments'
  for (const [query, expected] of [
    ['limit=1', [prodID]],
    [`before=${prodID}&limit=1`, [stagingID]],
    [`env=production&before=${prodID}`, []],
  ] as const) {
    const page = await request.get(`${history}?${query}`, { headers }).expect(200)
    assert.deepEqual((page.body as { id: number }[]).map(row => row.id), [...expected])
  }
  await request.get(history + '?before=invalid', { headers }).expect(400)

  r = await request.post(`${forge.baseURL}/api/repos/admin/deploys-e2e/deployments/${prodID}/approve`, { headers })
  assert.ok(r.ok)
  d = r.body
  assert.equal(d.state, 'in_progress')
  assert.equal(d.approved_by_name, 'admin')
  await request.post(production + '/deployments', concurrent).expect(409)

  r = await request.patch(`${forge.baseURL}/api/repos/admin/deploys-e2e/deployments/${prodID}`, {
    headers, data: { state: 'success', log_url: 'https://logs.example.com/abc' },
  })
  assert.ok(r.ok)
  d = r.body
  assert.equal(d.state, 'success')
  assert.equal(d.log_url, 'https://logs.example.com/abc')
  const attempts = await Promise.all([1, 2].map(() => request.post(production + '/deployments', concurrent)))
  assert.deepEqual(attempts.map(r => r.status).sort(), [201, 409])
  const next = attempts.find(r => r.ok)?.body.id
  await request.post(history + '/' + next + '/reject', { headers }).expect(200)
  await request.post(history + '/' + prodID + '/redeploy', {
    headers, data: { expected_latest_id: next, expected_latest_state: 'rejected' },
  }).expect(422)
})

test('redeployment atomically reserves the environment and reruns only the approved job', async () => {
  const admin = await signIn(webURL, 'admin', adminPassword)
  const headers = { Cookie: admin.cookieJar, 'X-CSRF-Token': admin.csrf }
  const suffix = crypto.randomUUID().slice(0, 8)
  const name = 'redeploy-' + suffix
  const repo = webURL + '/api/repos/admin/' + name
  const history = repo + '/deployments'
  const pipelines = repo + '/pipelines'
  const environments = repo + '/environments'
  const created = await request.post(webURL + '/api/repos', { headers, data: { name, is_private: true } }).expect(201)
  await request.post(repo + '/init', { headers, data: {} }).expect(201)
  await request.post(environments, { headers, data: { name: 'production' } }).expect(200)
  const configure = (shared: boolean) => request.put(repo + '/files', { headers, data: {
    branch: 'main', path: '.forge/workflow.yaml', message: 'Configure delivery and publishing',
    content: [
      'on: [workflow_dispatch]', 'jobs:', '  deliver:', '    environment: production',
      '    runs-on: [self-hosted, release]', '    steps:', '      - run: echo deliver',
      '  publish:', shared ? '    environment: production' : '',
      '    runs-on: [self-hosted, release]', '    steps:', '      - run: echo publish', '',
    ].join('\n'),
  } }).expect(200)
  await configure(false)
  const registered = await request.post(webURL + '/api/runners', { headers, data: {
    name, scope: 'repo', repo_id: Number(created.body.id), labels: ['self-hosted', 'release'],
  } }).expect(201)
  const auth = { Authorization: 'Bearer ' + String(registered.body.token) }
  const dispatch = async () => (await request.post(pipelines + '/dispatch', { headers, data: { branch: 'main' } }).expect(200)).body.pipeline_id
  const complete = async (pipeline: number) => {
    let jobName = ''
    await eventually(async () => {
      const claim = await request.post(webURL + '/api/runners/claim', { headers: auth })
      assert.equal(claim.status, 200)
      const { job, token } = claim.body
      assert.equal(job.pipeline_id, pipeline)
      jobName = job.name
      await request.post(webURL + '/api/runners/jobs/' + job.id + '/status', {
        headers: { ...auth, 'X-Job-Token': String(token) }, data: { status: 'success', exit_code: 0 },
      }).expect(204)
    })
    return jobName
  }
  const original = await dispatch()
  assert.deepEqual([await complete(original), await complete(original)].sort(), ['deliver', 'publish'])
  const latest = async () => (await request.get(history, { headers }).expect(200)).body[0]
  await eventually(async () => assert.equal((await latest()).redeploy_job, 'deliver'))
  const source = await latest()
  await configure(true)
  const redeploy = history + '/' + source.id + '/redeploy'
  const deployment = await request.post(environments + '/production/deployments', {
    headers, data: { branch: 'main', commit_sha: source.commit_sha },
  }).expect(201)
  const expected = { expected_latest_id: deployment.body.id, expected_latest_state: 'failed' }
  await request.patch(history + '/' + deployment.body.id, { headers, data: { state: 'failed' } }).expect(200)
  await request.post(redeploy, { headers, data: {} }).expect(400)
  await request.post(redeploy, { headers, data: { ...expected, expected_latest_id: source.id } }).expect(409)
  await request.post(redeploy, { headers, data: { ...expected, expected_latest_state: 'rejected' } }).expect(409)
  const username = 'writer-' + suffix
  const password = crypto.randomUUID()
  await request.post(webURL + '/api/admin/users', { headers, data: { username, email: username + '@example.test', password } }).expect(201)
  await request.post(repo + '/collaborators', { headers, data: { username, perm: 'write' } }).expect(201)
  const writer = await signIn(webURL, username, password)
  await request.post(redeploy, { headers: { Cookie: writer.cookieJar, 'X-CSRF-Token': writer.csrf }, data: expected }).expect(403)
  await request.post(environments, { headers, data: { name: 'production', branch_pattern: 'other' } }).expect(200)
  await request.post(redeploy, { headers, data: expected }).expect(403)
  await request.post(environments, { headers, data: { name: 'production', require_approval: true } }).expect(200)
  const [first, duplicate] = await Promise.all([1, 2].map(() => request.post(redeploy, { headers, data: expected }).expect(200)))
  assert.deepEqual(first.body, duplicate.body)
  const { new_pipeline_id: pipeline, deployment_id: id } = first.body
  assert.partialDeepStrictEqual(await latest(), { id, pipeline_id: pipeline, state: 'pending', commit_sha: source.commit_sha, triggered_by_name: 'admin' })
  const run = pipelines + '/' + pipeline
  await eventually(async () => {
    const detail = await request.get(run, { headers }).expect(200)
    assert.deepEqual(detail.body.jobs.map((job: { name: string }) => job.name), ['deliver'])
    assert.equal(detail.body.jobs[0].status, 'awaiting_approval')
  })
  const conflict = await dispatch()
  await eventually(async () => {
    const run = await request.get(pipelines + '/' + conflict, { headers }).expect(200)
    assert.equal(run.body.jobs.find((job: { name: string }) => job.name === 'deliver').status, 'failure')
  })
  await request.post(pipelines + '/' + conflict + '/cancel', { headers }).expect(204)
  await request.post(history + '/' + id + '/approve', { headers }).expect(200)
  await request.patch(history + '/' + id, { headers, data: { state: 'success' } }).expect(409)
  assert.equal(await complete(pipeline), 'deliver')
  await eventually(async () => assert.equal((await latest()).redeploy_job, 'deliver'))
  await request.post(run + '/retry', { headers }).expect(422)
  await request.post(redeploy, { headers, data: { expected_latest_id: id, expected_latest_state: 'success' } }).expect(409)
  const cancel = await dispatch()
  await eventually(async () => assert.equal((await latest()).pipeline_id, cancel))
  await request.post(pipelines + '/' + cancel + '/cancel', { headers }).expect(204)
  assert.equal((await latest()).state, 'failed')
  await request.post(environments, { headers, data: { name: 'production' } }).expect(200)
  const shared = await dispatch()
  await eventually(async () => {
    const detail = await request.get(pipelines + '/' + shared, { headers }).expect(200)
    assert.deepEqual(detail.body.jobs.map((job: { status: string }) => job.status).sort(), ['pending', 'queued-external'])
  })
  await complete(shared)
  assert.equal((await latest()).state, 'in_progress')
  await complete(shared)
  await eventually(async () => assert.equal((await latest()).state, 'success'))
  assert.equal((await latest()).redeploy_job, undefined)
})
