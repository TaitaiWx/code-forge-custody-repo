/// <reference types="@webgpu/types" />
import type { LightRenderer } from './webgl'

const shaderSource = `
struct Field {
  resolution: vec2f,
  center: f32,
  time: f32,
  emission: vec4f,
}
@group(0) @binding(0) var<uniform> field: Field;

@vertex fn vertex(@builtin(vertex_index) index: u32) -> @builtin(position) vec4f {
  let corner = vec2f(f32((index << 1u) & 2u), f32(index & 2u));
  return vec4f(corner * 2.0 - 1.0, 0.0, 1.0);
}

@fragment fn fragment(@builtin(position) position: vec4f) -> @location(0) vec4f {
  let p = vec2f(position.x / field.resolution.x - field.center, .5 - position.y / field.resolution.y);
  let upstream = clamp(-p.x / .185, 0.0, 1.0);
  let spread = pow(upstream, .70);
  let edge = (1.0 - smoothstep(.60, 1.0, upstream)) * (1.0 - smoothstep(-.003, .014, p.x));
  var wisps = 0.0;
  var mist = 0.0;
  for (var i = 0; i < 7; i++) {
    let strand = f32(i);
    let ribbon = (strand - 3.0) * .064
      + .070 * sin(upstream * 6.4 + strand * .52 - field.time * .34)
      + .032 * sin(upstream * 13.1 - strand * .44 + field.time * .23);
    let distancePx = abs(p.y - ribbon * spread) * field.resolution.y;
    wisps += exp(-distancePx * 1.65);
    mist += exp(-distancePx * .115);
  }
  let glow = p / vec2f(.048, .21);
  let focus = p / vec2f(.020, .09);
  let bloom = exp(-dot(glow, glow));
  let core = exp(-dot(focus, focus));
  let alpha = 1.0 - exp(-(bloom * .32 + core * .35 + edge * (.21 * wisps + .046 * mist)));
  let tint = mix(field.emission.rgb, vec3f(.95, .98, 1.0), .10 + core * .18);
  return vec4f(tint * alpha, alpha);
}`

export async function createWebgpuRenderer(canvas: HTMLCanvasElement, signal: AbortSignal, onLost: () => void): Promise<LightRenderer | null> {
  if (!window.isSecureContext || !navigator.gpu) return null
  const gpu = navigator.gpu
  const adapter = await gpu.requestAdapter({ powerPreference: 'low-power' })
  if (!adapter || signal.aborted) return null
  const device = await adapter.requestDevice()
  let context: GPUCanvasContext | null = null
  let uniform: GPUBuffer | undefined
  let closed = false
  function dispose() {
    if (closed) return
    closed = true
    signal.removeEventListener('abort', dispose)
    device.removeEventListener('uncapturederror', handleLoss)
    context?.unconfigure()
    uniform?.destroy()
    device.destroy()
  }
  function handleLoss() {
    if (!closed) onLost()
  }
  if (signal.aborted) { dispose(); return null }
  signal.addEventListener('abort', dispose, { once: true })
  try {
    context = canvas.getContext('webgpu')
    if (!context) { dispose(); return null }
    const surface = context
    const format = gpu.getPreferredCanvasFormat()
    device.pushErrorScope('validation')
    const module = device.createShaderModule({ code: shaderSource })
    const pipeline = await device.createRenderPipelineAsync({
      layout: 'auto', vertex: { module, entryPoint: 'vertex' },
      fragment: { module, entryPoint: 'fragment', targets: [{ format }] },
    })
    if (closed) return null
    uniform = device.createBuffer({ size: 32, usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST })
    const buffer = uniform
    const group = device.createBindGroup({ layout: pipeline.getBindGroupLayout(0), entries: [{ binding: 0, resource: { buffer } }] })
    surface.configure({ device, format, alphaMode: 'premultiplied' })
    if (await device.popErrorScope() || closed) { dispose(); return null }
    const data = new Float32Array(8)
    void device.lost.then(handleLoss)
    device.addEventListener('uncapturederror', handleLoss)
    return {
      draw({ width, height, center, rgb, time }) {
        data[0] = width
        data[1] = height
        data[2] = center
        data[3] = time
        data[4] = (rgb >> 16 & 255) / 255
        data[5] = (rgb >> 8 & 255) / 255
        data[6] = (rgb & 255) / 255
        device.queue.writeBuffer(buffer, 0, data)
        const encoder = device.createCommandEncoder()
        const pass = encoder.beginRenderPass({ colorAttachments: [{
          view: surface.getCurrentTexture().createView(), clearValue: { r: 0, g: 0, b: 0, a: 0 }, loadOp: 'clear', storeOp: 'store',
        }] })
        const left = Math.max(0, Math.floor((center - .19) * width))
        const right = Math.min(width, Math.ceil((center + .19) * width))
        pass.setScissorRect(left, 0, right - left, height)
        pass.setPipeline(pipeline)
        pass.setBindGroup(0, group)
        pass.draw(3)
        pass.end()
        device.queue.submit([encoder.finish()])
      },
      dispose,
    }
  } catch {
    dispose()
    return null
  }
}
