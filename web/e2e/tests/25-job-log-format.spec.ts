import assert from 'node:assert/strict'
import { test } from 'node:test'
import { createLogMatcher, parseLogText, stripLogText } from '../../src/components/jobLogText.ts'

test('ANSI styles persist across lines and reset without leaking escape codes into text', () => {
  const first = parseLogText('building \x1b[1;31merror')
  assert.equal(first.text, 'building error')
  assert.deepEqual(first.runs, [{ start: 0, style: {} }, {
    start: 9, style: { fontWeight: 700, color: 'var(--log-ansi-1)' },
  }])

  const next = parseLogText('details\x1b[0m done', first.style)
  assert.equal(next.text, 'details done')
  assert.deepEqual(next.runs, [{ start: 0, style: first.style }, { start: 7, style: {} }])
  assert.deepEqual(next.style, {})
})

test('ANSI color supports indexed and truecolor sequences without accepting arbitrary CSS', () => {
  const parsed = parseLogText('\x1b[38;5;196mred\x1b[48:2::12:34:56mbg\x1b[48;2;999;2;3minvalid')
  assert.equal(parsed.text, 'redbginvalid')
  assert.equal(parsed.runs?.[0].style.color, 'rgb(255 0 0)')
  assert.equal(parsed.style.backgroundColor, 'rgb(12 34 56)')
  assert.equal(parseLogText('\x1b[38;2;20;0;22mcolor').style.color, 'rgb(20 0 22)')
})

test('log controls are removed while markup remains literal text', () => {
  const input = '\x1b[2K\x1b]8;;https://example.com\x1b\\<img onerror="alert(1)">\x1b]8;;\x07'
  const expected = '<img onerror="alert(1)">'
  assert.equal(parseLogText(input).text, expected)
  assert.equal(stripLogText(input), expected)
})

test('log search treats punctuation literally and keeps UTF-16 match offsets', () => {
  const line = parseLogText('İ😀 Er\x1b[31mRoR.* errorZZ ERROR.*')
  const matcher = createLogMatcher('error.*')
  assert.deepEqual(matcher(line), [4, 20])
  assert.deepEqual(createLogMatcher('')(line), [])
})

test('dense log searches keep compact offsets without wrapping long lines', () => {
  const match = createLogMatcher('x')
  const offsets = match({ text: 'X'.repeat(16 * 1024) })
  assert.ok(ArrayBuffer.isView(offsets))
  assert.equal(offsets.byteLength, 32 * 1024)
  assert.equal(offsets.at(-1), 16383)
  assert.equal(match({ text: 'x'.repeat(65537) }).at(-1), 65536)
})
