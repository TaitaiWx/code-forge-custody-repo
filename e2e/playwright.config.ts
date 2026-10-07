import { defineConfig, devices } from '@playwright/test'

const BASE = process.env.FORGED_BASE_URL || 'http://127.0.0.1:18080'

export default defineConfig({
  testDir: './tests',
  fullyParallel: false, // these tests share state (one repo, one user)
  forbidOnly: !!process.env.CI,
  retries: process.env.CI ? 1 : 0,
  workers: 1,
  reporter: [['list'], ['html', { open: 'never' }]],
  use: {
    baseURL: BASE,
    trace: 'retain-on-failure',
    screenshot: 'only-on-failure',
    video: 'off',
  },
  projects: [
    { name: 'chromium', use: { ...devices['Desktop Chrome'] } },
  ],
  // No webServer here — tests assume forged is already running.
  // The fixture in tests/_fixture.ts boots a forged instance per-suite.
})
