import { useT } from '../i18n'

// Cheap heuristic — not zxcvbn-quality but enough to nudge users away from
// "password" and "12345678". Returns 0..4.
function score(pw: string): number {
  if (!pw) return 0
  let s = 0
  if (pw.length >= 8) s++
  if (pw.length >= 12) s++
  let cls = 0
  if (/[a-z]/.test(pw)) cls++
  if (/[A-Z]/.test(pw)) cls++
  if (/[0-9]/.test(pw)) cls++
  if (/[^A-Za-z0-9]/.test(pw)) cls++
  if (cls >= 3) s++
  if (cls >= 4 && pw.length >= 16) s++
  // Penalize obvious weak patterns.
  if (/^(password|qwerty|12345|admin|letmein)/i.test(pw)) s = Math.min(s, 1)
  if (/^[0-9]+$/.test(pw)) s = Math.min(s, 1)
  return Math.min(s, 4)
}

export default function PasswordStrength({ password }: { password: string }) {
  const t = useT()
  const sc = score(password)
  const labels = ['', 'pwstrength.weak', 'pwstrength.fair', 'pwstrength.good', 'pwstrength.strong']
  const colors = [
    'bg-bg-hover',
    'bg-red-500',
    'bg-amber-400',
    'bg-emerald-400',
    'bg-emerald-500',
  ]
  return (
    <div className="mt-1.5 space-y-1">
      <div className="flex gap-1 h-1">
        {[1, 2, 3, 4].map((i) => (
          <div
            key={i}
            className={'flex-1 rounded-sm transition-colors ' + (sc >= i ? colors[sc] : 'bg-bg-hover')}
          />
        ))}
      </div>
      <div className="flex items-center justify-between text-[11px] text-fg-subtle">
        <span>{password ? t(labels[sc] || 'pwstrength.weak') : ''}</span>
        <span>{t('pwstrength.help')}</span>
      </div>
    </div>
  )
}
