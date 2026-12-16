import assert from 'node:assert/strict'
import { test } from 'node:test'
import { readAIStream } from '../../src/aiStream.ts'

test('AI events tolerate byte boundaries, UTF-8, keepalives and CRLF', async () => {
  const bytes = new TextEncoder().encode(': ping\r\n\r\ndata: {"chunk":"代码"}\r\n\r\ndata: {"done":true,"model":"local"}\n\n')
  const stream = new ReadableStream<Uint8Array>({
    start(controller) {
      for (const byte of bytes) controller.enqueue(Uint8Array.of(byte))
      controller.close()
    },
  })
  const chunks: string[] = []
  const result = await readAIStream(stream, chunk => chunks.push(chunk))
  assert.deepEqual(chunks, ['代码'])
  assert.equal(result.model, 'local')
})

test('AI interruption never becomes a successful response', async () => {
  const body = new Response('data: {"chunk":"partial"}\n\n').body!
  await assert.rejects(readAIStream(body, () => {}), /interrupted/)
})
