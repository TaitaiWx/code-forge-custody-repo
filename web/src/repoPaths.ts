export function parseRepositoryPath(value: string) {
  const parts = value.trim().split('/')
  if (parts.length < 2 || parts.some(part => !part.trim() || part === '.' || part === '..' || part.includes('\\'))) return null
  return { owner: parts.slice(0, -1).join('/'), name: parts[parts.length - 1] }
}

export function repositoryPage(owner: string, name: string) {
  return `/${encodeURIComponent(owner)}/${encodeURIComponent(name)}`
}

export function repositoryFileSegment(ref: string, path = '') {
  return `${encodeURIComponent(ref)}/${path.split('/').map(encodeURIComponent).join('/')}`
}

export function repositoryFilePage(
  owner: string,
  name: string,
  view: 'tree' | 'blob' | 'history' | 'blame' | 'edit',
  ref: string,
  path = '',
) {
  return `${repositoryPage(owner, name)}/${view}/${repositoryFileSegment(ref, path)}`
}

export function decodeRepositorySegment(segment: string) {
  try {
    return decodeURIComponent(segment)
  } catch {
    return segment
  }
}

export function repositoryFileParams(pathname: string) {
  const parts = pathname.split('/')
  return {
    ref: decodeRepositorySegment(parts[4] ?? ''),
    path: parts.slice(5).map(decodeRepositorySegment).join('/'),
  }
}
