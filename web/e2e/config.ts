function required(name: string): string {
  const value = process.env[name]
  if (!value) throw new Error(`Set ${name} for the running Forge test environment`)
  return value
}

export const webURL = new URL(required('FORGED_TEST_BASE_URL')).origin
export const adminPassword = required('FORGED_TEST_ADMIN_PASSWORD')

export function rateLimitURL(): string {
  return new URL(required('FORGED_TEST_RATE_LIMIT_URL')).origin
}
