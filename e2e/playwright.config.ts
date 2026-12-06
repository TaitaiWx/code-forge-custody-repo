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
  // The worker fixture starts its own Rust server with isolated data.
})
