import type { CSSProperties } from 'react'

type LogStyle = Pick<CSSProperties, 'color' | 'backgroundColor' | 'fontWeight' | 'fontStyle'> & {
  underline?: boolean
  strikethrough?: boolean
  inverse?: boolean
}

type LogRun = { start: number; style: LogStyle }

const defaultStyle: LogStyle = {}
const logControl = /(?:\x1b\[|\x9b)([0-?]*[ -/]*)([@-~]|$)|(?:\x1b\]|\x9d)[^\x07\x1b\x9c]*(?:\x07|\x1b\\|\x9c|(?=\x1b|$))|(?:\x1b[P^_X]|[\x90\x98\x9e\x9f])[^\x1b\x9c]*(?:\x1b\\|\x9c|(?=\x1b|$))|\x1b[ -/]*[0-~]|[\x00-\x08\x0b-\x1f\x7f-\x9f]/g

function ansiColor(index: number): string {
  if (index < 16) return `var(--log-ansi-${index})`
  if (index >= 232) {
    const gray = 8 + (index - 232) * 10
    return `rgb(${gray} ${gray} ${gray})`
  }
  const cube = index - 16
  const level = [0, 95, 135, 175, 215, 255]
  return `rgb(${level[Math.floor(cube / 36)]} ${level[Math.floor(cube / 6) % 6]} ${level[cube % 6]})`
}

function extendedColor(mode: string | undefined, channels: string[]): string | undefined {
  const values = channels.map(channel => channel === '' ? NaN : Number(channel))
  if (!values.every(value => Number.isInteger(value) && value >= 0 && value <= 255)) return
  if (mode === '5' && values.length === 1) return ansiColor(values[0])
  if (mode === '2' && values.length === 3) return `rgb(${values.join(' ')})`
}

function applyRendition(parameters: string, previous: LogStyle): LogStyle {
  if (!/^[0-9;:]*$/.test(parameters)) return previous
  let style = { ...previous }
  const parametersList = parameters.split(';')
  for (let i = 0; i < parametersList.length; i++) {
    const [code, ...subparameters] = parametersList[i].split(':')
    const value = Number(code)
    if (value === 38 || value === 48) {
      let color: string | undefined
      if (subparameters.length) {
        const [mode, ...channels] = subparameters
        if (mode === '2' && channels.length === 4 && ['', '0'].includes(channels[0])) channels.shift()
        color = extendedColor(mode, channels)
      } else {
        const mode = parametersList[++i]
        const count = mode === '5' ? 1 : mode === '2' ? 3 : 0
        color = extendedColor(mode, parametersList.slice(i + 1, i + count + 1))
        i += count
      }
      if (color) style[value === 38 ? 'color' : 'backgroundColor'] = color
      continue
    }
    if (value >= 30 && value <= 37) style.color = ansiColor(value - 30)
    else if (value >= 40 && value <= 47) style.backgroundColor = ansiColor(value - 40)
    else if (value >= 90 && value <= 97) style.color = ansiColor(value - 82)
    else if (value >= 100 && value <= 107) style.backgroundColor = ansiColor(value - 92)
    else switch (value) {
      case 0: style = {}; break
      case 1: style.fontWeight = 700; break
      case 3: style.fontStyle = 'italic'; break
      case 4: style.underline = true; break
      case 7: style.inverse = true; break
      case 9: style.strikethrough = true; break
      case 22: delete style.fontWeight; break
      case 23: delete style.fontStyle; break
      case 24: delete style.underline; break
      case 27: delete style.inverse; break
      case 29: delete style.strikethrough; break
      case 39: delete style.color; break
      case 49: delete style.backgroundColor; break
    }
  }
  return Object.keys(style).length ? style : defaultStyle
}

export function stripLogText(source: string): string {
  return source.replace(logControl, '')
}

export function parseLogText(source: string, style = defaultStyle) {
  const runs: LogRun[] = []
  let text = ''
  let cursor = 0
  function append(end: number) {
    if (end <= cursor) return
    if (runs.at(-1)?.style !== style) runs.push({ start: text.length, style })
    text += source.slice(cursor, end)
  }

  for (const control of source.matchAll(logControl)) {
    append(control.index)
    if (control[2] === 'm') style = applyRendition(control[1], style)
    cursor = control.index + control[0].length
  }
  append(source.length)
  const styled = runs.length > 1 || (runs.length === 1 && runs[0].style !== defaultStyle)
  return { text, runs: styled ? runs : undefined, style }
}

const noMatches: readonly number[] = []
type MatchOffsets = readonly number[] | Uint16Array | Uint32Array

// Keep a one-to-one mapping so offsets still address the original UTF-16 text.
function foldLogText(text: string): string {
  if (!/[^\x00-\x7f]/.test(text)) return text.toUpperCase()
  return text.replace(/\p{Cased}/gu, char => {
    if (char === 'ı' || char === 'İ') return char
    const lower = char.toLowerCase()
    const upper = lower.toUpperCase()
    return upper.length === char.length ? upper : lower
  })
}

export function createLogMatcher(query: string) {
  const needle = foldLogText(query)
  const cache = new WeakMap<{ text: string }, MatchOffsets>()
  return (line: { text: string }): MatchOffsets => {
    if (!needle || needle.length > line.text.length) return noMatches
    const cached = cache.get(line)
    if (cached) return cached
    const offsets: number[] = []
    const text = foldLogText(line.text)
    for (let i = text.indexOf(needle); i !== -1; i = text.indexOf(needle, i + needle.length)) {
      offsets.push(i)
    }
    let result: MatchOffsets = offsets.length ? offsets : noMatches
    if (offsets.length >= 32) {
      result = offsets[offsets.length - 1] <= 0xffff ? new Uint16Array(offsets) : new Uint32Array(offsets)
    }
    cache.set(line, result)
    return result
  }
}
