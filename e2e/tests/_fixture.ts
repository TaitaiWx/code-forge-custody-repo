import { test as base, expect } from '@playwright/test'
import { execSync, spawn, ChildProcess } from 'child_process'
import { mkdtempSync, rmSync } from 'fs'
import { tmpdir } from 'os'
import path from 'path'

// Boots a fresh forged instance for the test session. Cheaper than docker
// because we just spawn the binary against a temp data-dir.
//
// Reuse one instance for the whole file via test.describe.configure({ mode: 'serial' })
// and the worker fixture below.
//
// Caller env: FORGED_BIN (default: ../forged), FORGED_PORT (auto-picked if empty).

const BIN = process.env.FORGED_BIN || path.join(__dirname, '..', '..', 'forged')

function pickPort(): number {
  // Naive: pick a high port + hope it's free. For real CI use a proper picker.
  return 18080 + Math.floor(Math.random() * 100)
}

async function fetchHealth(p: number): Promise<boolean> {
  try {
    const r = await fetch(`http://127.0.0.1:${p}/api/health`)
    return r.ok
  } catch {
    return false
  }
}

// Options for bootForged. `keepRateLimit` is for the rate-limit spec
// specifically — it explicitly tests that the rate limiter rate-limits, so
// the bypass env must NOT be set for that one spec.
export type BootOpts = { keepRateLimit?: boolean }

// Handle returned by bootForged. Carries everything the test needs plus
// the process+dataDir so shutdownForged knows what to kill. Previously the
// fixture used module-scope state, which broke when two specs (the shared
// fixture and 08-rate-limit's dedicated one) tried to coexist.
export type ForgeHandle = {
  port: number
  csrf: string
  cookieJar: string
  baseURL: string
  proc: ChildProcess
  dataDir: string
}

export async function bootForged(opts: BootOpts = {}): Promise<ForgeHandle> {
  // Default env for the shared fixture: rate-limit DISABLED so specs that
  // fire many requests in tight loops (anon public-repo endpoint sweep,
  // PR seeding, etc.) don't false-fail mid-burst with a 429. Specs that
  // want to assert rate-limiter behavior boot their own forged with
  // `keepRateLimit: true`.
  const env: NodeJS.ProcessEnv = {
    ...process.env,
    FORGED_BACKUP_SCHEDULE_HOURS: '0',
  }
  if (!opts.keepRateLimit) {
    env.FORGED_DISABLE_RATE_LIMIT = '1'
  }

  // Boot loop with retry: two fixtures running in the same worker can
  // randomly pick the same port. Up to 6 attempts, fresh data-dir each time,
  // so a stale dir from a crashed boot doesn't poison the next try.
  let lastErr: Error | null = null
  for (let attempt = 0; attempt < 6; attempt++) {
    const dataDir = mkdtempSync(path.join(tmpdir(), 'forged-e2e-'))
    const port = pickPort()
    try {
      execSync(`echo testpass1234 | ${BIN} init -data-dir=${dataDir} -admin=admin -email=admin@test.local`,
        { stdio: 'pipe' })
    } catch (e) {
      lastErr = e as Error
      try { rmSync(dataDir, { recursive: true, force: true }) } catch {}
      continue
    }
    const proc = spawn(BIN, [
      'serve',
      `--data-dir=${dataDir}`,
      `--http=127.0.0.1:${port}`,
      `--ssh=127.0.0.1:${port + 1}`,
    ], { env, stdio: ['ignore', 'pipe', 'pipe'] })
    // Wait for /api/health
    let healthy = false
    for (let i = 0; i < 50; i++) {
      if (await fetchHealth(port)) { healthy = true; break }
      await new Promise((r) => setTimeout(r, 200))
    }
    if (!healthy) {
      lastErr = new Error(`forged failed to start on port ${port} (attempt ${attempt + 1})`)
      try { proc.kill('SIGTERM') } catch {}
      try { rmSync(dataDir, { recursive: true, force: true }) } catch {}
      continue
    }
    return finishBoot({ proc, dataDir, port })
  }
  throw lastErr ?? new Error('forged failed to start after retries')
}

async function finishBoot(b: { proc: ChildProcess; dataDir: string; port: number }): Promise<ForgeHandle> {
  const { proc, dataDir, port } = b
  // Login + capture session cookie + CSRF
  const loginResp = await fetch(`http://127.0.0.1:${port}/api/auth/login`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ username: 'admin', password: 'testpass1234' }),
  })
  if (!loginResp.ok) throw new Error('login failed')
  const setCookies = loginResp.headers.getSetCookie?.() || []
  const cookieJar = setCookies.map((c) => c.split(';')[0]).join('; ')
  const csrfMatch = /forged_csrf=([^;]+)/.exec(cookieJar)
  const csrf = csrfMatch ? csrfMatch[1] : ''
  return { port, csrf, cookieJar, baseURL: `http://127.0.0.1:${port}`, proc, dataDir }
}

export function shutdownForged(h?: ForgeHandle) {
  if (!h) return
  try { h.proc.kill('SIGTERM') } catch {}
  try { rmSync(h.dataDir, { recursive: true, force: true }) } catch {}
}

// Per-worker fixture: one instance for all tests in a worker. The handle
// includes proc+dataDir so we tear down cleanly.
type Fixtures = { forge: ForgeHandle }

export const test = base.extend<{}, Fixtures>({
  forge: [async ({}, use) => {
    const f = await bootForged()
    await use(f)
    shutdownForged(f)
  }, { scope: 'worker', auto: false }],
})

export { expect }
