export interface LightFrame {
  width: number
  height: number
  center: number
  rgb: number
  time: number
}

export interface LightRenderer {
  draw(frame: LightFrame): void
  dispose(): void
}

const vertexSource = `#version 300 es
void main() {
  vec2 corner = vec2((gl_VertexID << 1) & 2, gl_VertexID & 2);
  gl_Position = vec4(corner * 2.0 - 1.0, 0.0, 1.0);
}`

const fragmentSource = `#version 300 es
precision highp float;
uniform vec2 resolution;
uniform vec3 emission;
uniform float center;
uniform float time;
out vec4 pixel;

void main() {
  vec2 p = gl_FragCoord.xy / resolution - vec2(center, .5);
  float upstream = clamp(-p.x / .185, 0.0, 1.0);
  float spread = pow(upstream, .70);
  float edge = (1.0 - smoothstep(.60, 1.0, upstream)) * (1.0 - smoothstep(-.003, .014, p.x));
  float wisps = 0.0;
  float mist = 0.0;
  for (int i = 0; i < 7; ++i) {
    float strand = float(i);
    float ribbon = (strand - 3.0) * .064;
    ribbon += .070 * sin(upstream * 6.4 + strand * .52 - time * .34);
    ribbon += .032 * sin(upstream * 13.1 - strand * .44 + time * .23);
    float distancePx = abs(p.y - ribbon * spread) * resolution.y;
    wisps += exp(-distancePx * 1.65);
    mist += exp(-distancePx * .115);
  }
  float bloom = exp(-dot(p / vec2(.048, .21), p / vec2(.048, .21)));
  float core = exp(-dot(p / vec2(.020, .09), p / vec2(.020, .09)));
  float light = bloom * .32 + core * .35 + edge * (.21 * wisps + .046 * mist);
  float alpha = 1.0 - exp(-light);
  vec3 tint = mix(emission, vec3(.95, .98, 1.0), .10 + core * .18);
  pixel = vec4(tint * alpha, alpha);
}`

function createField(gl: WebGL2RenderingContext) {
  const program = gl.createProgram()
  if (!program) return null
  for (const [type, source] of [[gl.VERTEX_SHADER, vertexSource], [gl.FRAGMENT_SHADER, fragmentSource]] as const) {
    const shader = gl.createShader(type)
    if (!shader) {
      gl.deleteProgram(program)
      return null
    }
    gl.shaderSource(shader, source)
    gl.compileShader(shader)
    gl.attachShader(program, shader)
    gl.deleteShader(shader)
  }
  gl.linkProgram(program)
  if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
    gl.deleteProgram(program)
    return null
  }
  return {
    program,
    size: gl.getUniformLocation(program, 'resolution'),
    emission: gl.getUniformLocation(program, 'emission'),
    center: gl.getUniformLocation(program, 'center'),
    time: gl.getUniformLocation(program, 'time'),
  }
}

export function createWebglRenderer(canvas: HTMLCanvasElement): LightRenderer | null {
  const gl = canvas.getContext('webgl2', {
    alpha: true, premultipliedAlpha: true, antialias: false, depth: false, stencil: false, powerPreference: 'low-power',
  })
  if (!gl) return null
  const field = createField(gl)
  if (!field) return null
  return {
    draw({ width, height, center, rgb, time }) {
      gl.viewport(0, 0, width, height)
      gl.disable(gl.SCISSOR_TEST)
      gl.clearColor(0, 0, 0, 0)
      gl.clear(gl.COLOR_BUFFER_BIT)
      gl.enable(gl.SCISSOR_TEST)
      gl.scissor(Math.floor((center - .19) * width), 0, Math.ceil(.38 * width) + 1, height)
      gl.useProgram(field.program)
      gl.uniform2f(field.size, width, height)
      gl.uniform3f(field.emission, (rgb >> 16 & 255) / 255, (rgb >> 8 & 255) / 255, (rgb & 255) / 255)
      gl.uniform1f(field.center, center)
      gl.uniform1f(field.time, time)
      gl.drawArrays(gl.TRIANGLES, 0, 3)
    },
    dispose() {
      gl.deleteProgram(field.program)
      if (!gl.isContextLost()) gl.getExtension('WEBGL_lose_context')?.loseContext()
    },
  }
}
