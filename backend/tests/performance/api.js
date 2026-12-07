// k6 load test against forged. Run:
//   k6 run --vus 50 --duration 60s backend/tests/performance/api.js
// Tests the read paths real users hit: repo home, file tree, blob, commits,
// PR list, issue list. NO writes. Auth via PAT in env.
//
// Set BASE_URL (default http://localhost:8080) and FORGED_PAT (a personal
// access token) before running.

import http from 'k6/http'
import { sleep, check } from 'k6'
import { Trend } from 'k6/metrics'

export const options = {
  // Steady scenario for quick smoke:
  vus: __ENV.VUS ? parseInt(__ENV.VUS) : 25,
  duration: __ENV.DURATION || '30s',

  thresholds: {
    checks:                  ['rate>0.99'],
    http_req_duration:        ['p(95)<500'],   // 95% under 500ms
    http_req_failed:          ['rate<0.01'],   // < 1% errors
    'http_req_duration{kind:tree}':    ['p(95)<300'],
    'http_req_duration{kind:blob}':    ['p(95)<400'],
    'http_req_duration{kind:commits}': ['p(95)<400'],
  },
}

const BASE = __ENV.BASE_URL || 'http://localhost:8080'
const PAT  = __ENV.FORGED_PAT  // required

if (!PAT) {
  throw new Error('Set FORGED_PAT env var to a personal access token')
}

const headers = { Authorization: `Bearer ${PAT}` }

const treeTrend = new Trend('tree_ms')
const blobTrend = new Trend('blob_ms')

export default function () {
  // 1. List repos (cheap)
  let r = http.get(`${BASE}/api/repos`, { headers, tags: { kind: 'repos' } })
  check(r, { 'repos 200': (x) => x.status === 200 })

  if (r.status !== 200) {
    sleep(1)
    return
  }
  const repos = r.json()
  if (!check(repos, { 'at least one visible repository': (items) => Array.isArray(items) && items.length > 0 })) {
    sleep(1)
    return
  }
  const repo = repos[Math.floor(Math.random() * repos.length)]
  const path = `${repo.owner}/${repo.name}`

  // 2. Repo home (clone-urls + insights are cheap, both hit DB)
  r = http.get(`${BASE}/api/repos/${path}`, { headers, tags: { kind: 'repo' } })
  check(r, { 'repo 200': (x) => x.status === 200 })

  // 3. Tree at default branch
  const branch = repo.default_branch || 'main'
  r = http.get(`${BASE}/api/repos/${path}/tree/${branch}/`, { headers, tags: { kind: 'tree' } })
  check(r, { 'tree 200/404': (x) => x.status === 200 || x.status === 404 })
  treeTrend.add(r.timings.duration)

  // 4. README or another file from the tree.
  if (r.status === 200) {
    const tree = r.json()
    const files = (tree || []).filter((e) => (e.type || e.Type) === 'blob')
    const file = files.find((e) => /^readme\.md$/i.test(e.name || e.Name)) || files[0]
    if (file) {
      const name = encodeURIComponent(file.name || file.Name)
      const b = http.get(`${BASE}/api/repos/${path}/blob/${branch}/${name}`, { headers, tags: { kind: 'blob' } })
      check(b, { 'blob 200': (x) => x.status === 200 })
      blobTrend.add(b.timings.duration)
    }
  }

  // 5. Commits
  r = http.get(`${BASE}/api/repos/${path}/commits?limit=20`, { headers, tags: { kind: 'commits' } })
  check(r, { 'commits 200': (x) => x.status === 200 })

  // 6. PRs + Issues + Pipelines
  for (const kind of ['prs', 'issues', 'pipelines']) {
    r = http.get(`${BASE}/api/repos/${path}/${kind}`, { headers, tags: { kind } })
    check(r, { [`${kind} 200`]: (x) => x.status === 200 })
  }

  sleep(Math.random() * 2)
}
