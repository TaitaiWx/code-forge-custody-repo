import assert from 'node:assert/strict'
import { test } from 'node:test'
import { adminPassword, webURL } from '../config.ts'
import { request, signIn } from '../request.ts'

test('organization CI limits persist after an administrator updates them', async () => {
  const { cookieJar, csrf } = await signIn(webURL, 'admin', adminPassword)
  const headers = { Cookie: cookieJar, 'X-CSRF-Token': csrf }
  const name = 'ci-capacity-org'
  await request.post(webURL + '/api/orgs', { headers, data: { name } }).expect(201)

  const endpoint = webURL + '/api/orgs/' + name + '/ci-capacity'
  const initial = await request.get(endpoint, { headers }).expect(200)
  assert.partialDeepStrictEqual(initial.body, { pipeline_limit: 4, runner_job_limit: 16 })

  const limits = { pipeline_limit: 2, runner_job_limit: 5 }
  await request.put(endpoint, { headers, data: limits }).expect(204)
  const saved = await request.get(endpoint, { headers }).expect(200)
  assert.partialDeepStrictEqual(saved.body, limits)
})
