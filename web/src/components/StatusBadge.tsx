type Variant = 'open' | 'merged' | 'closed' | 'success' | 'failure' | 'running' | 'pending' | 'canceled'

const styles: Record<Variant, string> = {
  open: 'bg-emerald-950/40 text-emerald-300 border border-emerald-900/50',
  merged: 'bg-violet-950/40 text-violet-300 border border-violet-900/50',
  closed: 'bg-red-950/40 text-red-300 border border-red-900/50',
  success: 'bg-emerald-950/40 text-emerald-300 border border-emerald-900/50',
  failure: 'bg-red-950/40 text-red-300 border border-red-900/50',
  running: 'bg-blue-950/40 text-blue-300 border border-blue-900/50',
  pending: 'bg-amber-950/40 text-amber-300 border border-amber-900/50',
  canceled: 'bg-zinc-800 text-zinc-300 border border-zinc-700',
}

export default function StatusBadge({ status }: { status: string }) {
  const v = (styles[status as Variant] ? status : 'pending') as Variant
  return (
    <span
      className={
        'inline-flex items-center text-[10px] uppercase tracking-wider rounded px-1.5 py-0.5 ' +
        styles[v]
      }
    >
      {status}
    </span>
  )
}
