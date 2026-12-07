import assert, { AssertionError } from 'node:assert/strict'
import { setTimeout as delay } from 'node:timers/promises'

export async function eventually(check: () => void | Promise<void>, timeout = 5_000) {
  const deadline = performance.now() + timeout
  for (;;) {
    try {
      await check()
      return
    } catch (error) {
      if (!(error instanceof AssertionError) || performance.now() >= deadline) throw error
      await delay(100)
    }
  }
}

export function assertVisible(target: { visible(): Promise<boolean> }, timeout?: number) {
  return eventually(async () => assert.equal(await target.visible(), true), timeout)
}
