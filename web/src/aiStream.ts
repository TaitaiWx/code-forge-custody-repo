type Completion = {
  model?: string
  error?: string
  sources?: { path: string; snippet: string }[]
}

export async function readAIStream(body: ReadableStream<Uint8Array>, onChunk: (chunk: string) => void): Promise<Completion> {
  const reader = body.getReader()
  const decoder = new TextDecoder('utf-8', { fatal: true })
  let buffer = ''
  try {
    for (;;) {
      const { value, done } = await reader.read()
      if (done) throw new Error('AI stream interrupted')
      buffer += decoder.decode(value, { stream: true })
      const frames = buffer.split(/\r?\n\r?\n/)
      buffer = frames.pop() ?? ''
      if (buffer.length > 1024 * 1024) throw new Error('AI event too large')
      for (const frame of frames) {
        const data = frame.split(/\r?\n/).filter(line => line.startsWith('data:')).map(line => line.slice(5)).join('\n')
        if (!data) continue
        const event: Completion & { chunk?: string; done?: boolean } = JSON.parse(data)
        if (typeof event.chunk === 'string') onChunk(event.chunk)
        if (event.done === true) return event
      }
    }
  } finally {
    await reader.cancel().catch(() => undefined)
    reader.releaseLock()
  }
}
