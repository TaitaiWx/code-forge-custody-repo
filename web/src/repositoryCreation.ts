export function validRepositoryName(name: string) {
  return /^[a-z\d._-]{1,64}$/i.test(name) && name !== '.' && name !== '..' && !name.toLowerCase().endsWith('.wiki')
}

export function importSource(raw: string) {
  const value = raw.trim()
  if (!value || value.length > 4096 || /[\s\\]/u.test(value)) return null
  try {
    const source = new URL(value)
    if (!['https:', 'http:'].includes(source.protocol) || source.username || source.password || /[?#]/.test(value)) return null
    return source
  } catch { return null }
}

export function suggestedRepositoryName(source: URL | null) {
  const segment = source?.pathname.split('/').filter(Boolean).at(-1)
  if (!segment) return ''
  try { return decodeURIComponent(segment).replace(/\.git$/, '') } catch { return '' }
}
