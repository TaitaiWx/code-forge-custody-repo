import type { ColorScheme } from 'minerva-design'
import type { Job } from './api'
import type { IconName } from './components/Icon'

type StatusPresentation = {
  color: ColorScheme
  labelKey: string
  icon: IconName
}

const presentation: Record<string, StatusPresentation> = {
  pending: { color: 'warning', labelKey: 'pipelines.status.pending', icon: 'clock' },
  'queued-external': { color: 'warning', labelKey: 'work.queuedExternal', icon: 'clock' },
  'queued-local': { color: 'warning', labelKey: 'work.queuedLocal', icon: 'clock' },
  'queued-shell': { color: 'warning', labelKey: 'work.queuedShell', icon: 'clock' },
  running: { color: 'primary', labelKey: 'pipelines.status.running', icon: 'refresh' },
  in_progress: { color: 'primary', labelKey: 'work.in_progress', icon: 'refresh' },
  awaiting_approval: { color: 'warning', labelKey: 'work.awaitingApproval', icon: 'lock' },
  manual_pending: { color: 'warning', labelKey: 'work.manual_pending', icon: 'lock' },
  success: { color: 'success', labelKey: 'pipelines.status.success', icon: 'check' },
  failure: { color: 'danger', labelKey: 'pipelines.status.failure', icon: 'close' },
  failed: { color: 'danger', labelKey: 'work.failed', icon: 'close' },
  canceled: { color: 'neutral', labelKey: 'pipelines.status.canceled', icon: 'close' },
  skipped: { color: 'neutral', labelKey: 'work.skipped', icon: 'arrow' },
}

export function pipelineStatusPresentation(status: string): StatusPresentation {
  return Object.hasOwn(presentation, status)
    ? presentation[status]
    : { color: 'neutral', labelKey: status, icon: 'clock' }
}

export function pipelineDisplayStatus(status: string, jobs: readonly Job[]): string {
  if (!['pending', 'running', 'awaiting_approval'].includes(status) || !jobs.length) return status
  const states = new Set(jobs.map(job => job.status))
  if (states.has('running')) return 'running'
  const queues = ['queued-external', 'queued-local', 'queued-shell'].filter(queue => states.has(queue))
  if (queues.length) return queues.length === 1 ? queues[0] : 'pending'
  if (states.has('awaiting_approval')) return 'awaiting_approval'
  if (states.has('manual_pending')) return 'manual_pending'
  return states.has('pending') ? 'pending' : status
}
