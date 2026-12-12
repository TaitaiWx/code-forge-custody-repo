import { useOutletContext } from 'react-router-dom'
import type { Repo, User } from './api'

export function useRepositoryAccess() {
  const { repo, canAdmin, viewer } = useOutletContext<{ repo: Repo; canAdmin: boolean; viewer?: User }>()
  return {
    canWrite: !!repo.can_write && !repo.is_archived,
    canContribute: !!viewer && !repo.is_archived,
    canManageEnvironment: canAdmin && !repo.is_archived && !!repo.can_write,
    viewer,
  }
}
