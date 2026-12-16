import assert from 'node:assert/strict'
import { test } from 'node:test'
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

  r = await request.patch(`${forge.baseURL}/api/repos/admin/deploys-e2e/deployments/${prodID}`, {
    headers, data: { state: 'success', log_url: 'https://logs.example.com/abc' },
  })
  assert.ok(r.ok)
  d = r.body
  assert.equal(d.state, 'success')
  assert.equal(d.log_url, 'https://logs.example.com/abc')
})
