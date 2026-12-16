import { Tooltip } from 'minerva-design'
import { useLang } from '../i18n'

export default function RelativeTime({ date }: { date: string | Date }) {
  const [lang] = useLang()
  const time = typeof date === 'string' ? new Date(date) : date
  if (!Number.isFinite(time.getTime())) return null
  const seconds = (time.getTime() - Date.now()) / 1000
  const units = [
    ['year', 365 * 86400], ['month', 30 * 86400], ['day', 86400], ['hour', 3600], ['minute', 60], ['second', 1],
  ] as const
  const [unit, duration] = units.find(([, size]) => Math.abs(seconds) >= size) ?? units[units.length - 1]
  const locale = lang === 'zh' ? 'zh-CN' : 'en'
  const value = new Intl.RelativeTimeFormat(locale, { numeric: 'auto', style: 'short' }).format(Math.trunc(seconds / duration), unit)
  return <Tooltip asChild content={time.toLocaleString(locale)}>
    <time dateTime={time.toISOString()}>{value}</time>
  </Tooltip>
}
