import { Badge, type ColorScheme } from 'minerva-design'
import { CheckCircleIcon, MinusCircleIcon, XCircleIcon } from 'minerva-design/icons'
import { useT } from '../i18n'
import { pipelineStatusPresentation } from '../pipelineStatus'
import { Icon, type IconName } from './Icon'

const states: Record<string, [ColorScheme, string]> = {
  open: ['success', 'work.openState'],
  merged: ['primary', 'prs.merged'],
  closed: ['neutral', 'prs.closed'],
  success: ['success', 'pipelines.status.success'],
  failure: ['danger', 'pipelines.status.failure'],
  failed: ['danger', 'work.failed'],
  rejected: ['danger', 'work.rejected'],
  running: ['info', 'pipelines.status.running'],
  in_progress: ['info', 'work.in_progress'],
  pending: ['warning', 'pipelines.status.pending'],
  awaiting_approval: ['warning', 'work.awaitingApproval'],
  'queued-external': ['warning', 'work.queuedExternal'],
  'queued-local': ['warning', 'work.queuedLocal'],
  'queued-shell': ['warning', 'work.queuedShell'],
  manual_pending: ['warning', 'work.manual_pending'],
  canceled: ['neutral', 'pipelines.status.canceled'],
  skipped: ['neutral', 'work.skipped'],
}

function StatusLight({ active }: { active: boolean }) {
  return <span aria-hidden="true" className="status-light" data-emitting={active || undefined} />
}

export default function StatusBadge({ status }: { status: string }) {
  const t = useT()
  const state = states[status]
  return <Badge role="none" className="status-badge" color={state?.[0] ?? 'neutral'} variant="subtle" size="small"
    icon={<StatusLight active={status === 'running' || status === 'in_progress'} />}>{state ? t(state[1]) : status}</Badge>
}

function PipelineIcon({ status, icon }: { status: string; icon: IconName }) {
  if (status === 'failure' || status === 'failed') return <XCircleIcon size={14} />
  if (status === 'success') return <CheckCircleIcon size={14} />
  if (status === 'canceled') return <MinusCircleIcon size={14} />
  return <Icon name={icon} size={14} />
}

export function PipelineStatusBadge({ status, showIcon = false }: { status: string; showIcon?: boolean }) {
  const t = useT()
  const { color, labelKey, icon } = pipelineStatusPresentation(status)
  return <Badge role="none" className="status-badge" color={color} variant="subtle" size="small"
    icon={showIcon ? <PipelineIcon status={status} icon={icon} /> : <StatusLight active={status === 'running' || status === 'in_progress'} />}>{t(labelKey)}</Badge>
}
