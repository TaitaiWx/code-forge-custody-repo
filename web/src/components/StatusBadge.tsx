import { Badge, type ColorScheme } from 'minerva-design'

const colors: Record<string, ColorScheme> = {
  open: 'success',
  merged: 'primary',
  closed: 'danger',
  success: 'success',
  failure: 'danger',
  running: 'info',
  pending: 'warning',
  canceled: 'neutral',
}

export default function StatusBadge({ status }: { status: string }) {
  return <Badge color={colors[status] ?? 'warning'} variant="subtle" size="small" role="none">{status}</Badge>
}
