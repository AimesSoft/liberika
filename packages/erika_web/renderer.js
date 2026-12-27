import { DanmakuBatch, DANMAKU_INSTANCE_BYTES } from "./danmaku_batch.js";
import { clearSubtitleImages, updateSubtitleImages } from "./subtitle_images.js";

// WebGL2 presentation. VideoFrame stays in the browser; only glyph masks cross
// the WASM boundary. A comment's masks are unioned before applying opacity once.
const quad = `const vec2 q[6]=vec2[6](vec2(0,0),vec2(1,0),vec2(0,1),vec2(0,1),vec2(1,0),vec2(1,1));`;
const vertex = `#version 300 es
precision highp float; ${quad}
uniform vec2 resolution; uniform vec4 rect; out vec2 uv;
void main(){uv=q[gl_VertexID]; vec2 p=rect.xy+uv*rect.zw; gl_Position=vec4(p/resolution*vec2(2,-2)+vec2(-1,1),0,1);}`;
const fragment = `#version 300 es
precision highp float; in vec2 uv; uniform sampler2D image; uniform vec4 color; uniform int mode; out vec4 pixel;
void main(){vec4 t=texture(image,uv); pixel=mode==0?t:vec4(color.rgb*color.a*t.r,color.a*t.r);}`;
const pictureVertex = `#version 300 es
precision highp float;
layout(location=0) in vec4 box;
layout(location=1) in vec4 tex;
layout(location=2) in float alpha;
uniform vec2 resolution;
out vec2 uv;
flat out float opacity;
void main() {
  vec2 unit = vec2(gl_VertexID & 1, gl_VertexID >> 1);
  uv = tex.xy + unit * tex.zw;
  opacity = alpha;
  vec2 p = box.xy + unit * box.zw;
  gl_Position = vec4(p / resolution * vec2(2,-2) + vec2(-1,1), 0, 1);
}`;
const pictureFragment = `#version 300 es
precision highp float;
in vec2 uv;
flat in float opacity;
uniform sampler2D image;
out vec4 pixel;
void main(){pixel=texture(image,uv)*opacity;}`;
const commentVertex = `#version 300 es
precision highp float;
precision highp int;
layout(location=0) in vec4 box;
layout(location=1) in vec4 fill;
layout(location=2) in vec4 outline;
layout(location=3) in vec4 shade;
layout(location=4) in uvec2 glyphRange;
uniform vec2 resolution;
flat out vec4 fillColor;
flat out vec4 outlineColor;
flat out vec3 shadow;
flat out uvec2 span;
void main() {
  vec2 unit = vec2(gl_VertexID & 1, gl_VertexID >> 1);
  vec2 p = box.xy + unit * box.zw;
  gl_Position = vec4(p / resolution * vec2(2,-2) + vec2(-1,1), 0, 1);
  fillColor = fill;
  outlineColor = outline;
  shadow = shade.xyz;
  span = glyphRange;
}`;
const commentFragment = `#version 300 es
precision highp float;
precision highp int;
uniform highp sampler2D glyphData;
uniform highp sampler2D fillMask;
uniform highp sampler2D outlineMask;
uniform vec2 resolution;
flat in vec4 fillColor;
flat in vec4 outlineColor;
flat in vec3 shadow;
flat in uvec2 span;
out vec4 pixel;
bool inside(vec2 p) {
  return all(greaterThanEqual(p, vec2(0))) && all(lessThanEqual(p, vec2(1)));
}
void main() {
  vec2 p = vec2(gl_FragCoord.x, resolution.y - gl_FragCoord.y);
  vec3 mask = vec3(0);
  int stride = textureSize(glyphData, 0).x / 2;
  for (int i = int(span.x); i < int(span.x + span.y); i++) {
    ivec2 pos = ivec2((i % stride) * 2, i / stride);
    vec4 box = texelFetch(glyphData, pos, 0);
    if (box.z <= 0. || box.w <= 0.) continue;
    vec4 atlas = texelFetch(glyphData, pos + ivec2(1,0), 0);
    vec2 local = (p - box.xy) / box.zw;
    if (inside(local)) {
      vec2 uv = atlas.xy + local * atlas.zw;
      mask.r = max(mask.r, textureLod(fillMask, uv, 0.).r);
      mask.g = max(mask.g, textureLod(outlineMask, uv, 0.).r);
    }
    vec2 shifted = (p - (box.xy + shadow.xy)) / box.zw;
    if (shadow.z > 0. && inside(shifted)) {
      vec2 uv = atlas.xy + shifted * atlas.zw;
      mask.b = max(mask.b, textureLod(outlineMask, uv, 0.).r);
    }
  }
  float a = mask.r + (1. - mask.r) * (mask.g + (1. - mask.g) * mask.b * shadow.z);
  vec3 rgb = fillColor.rgb * mask.r + outlineColor.rgb * mask.g * (1. - mask.r);
  pixel = vec4(rgb, a) * fillColor.a;
}`;

// Two adjacent RGBA32F texels per glyph. A row fits the minimum WebGL2 limit.
const GLYPHS_PER_ROW = 1024;
export class Renderer {
  constructor(canvas) {
    this.backend = "webgl2";
    this.canvas = canvas;
    const gl = (this.gl = canvas.getContext("webgl2", {
      alpha: false,
      antialias: false,
      depth: false,
      stencil: false,
      preserveDrawingBuffer: false,
    }));
    if (!gl) throw new Error("WebGL2 is unavailable");
    this.basic = this.program(vertex, fragment);
    this.comment = this.program(commentVertex, commentFragment);
    this.picture = this.program(pictureVertex, pictureFragment);
    this.video = null;
    this.hasVideo = false;
    this.fill = this.texture();
    this.outline = this.texture();
    this.glyphData = this.texture(gl.NEAREST);
    this.glyphRows = 0;
    this.danmakuBatch = new DanmakuBatch();
    this.subtitleImages = [];
    this.emoji = this.texture();
    this.instances = gl.createBuffer();
    this.pictureInstances = gl.createBuffer();
    this.commentVao = gl.createVertexArray();
    gl.bindVertexArray(this.commentVao);
    gl.bindBuffer(gl.ARRAY_BUFFER, this.instances);
    for (let i = 0; i < 4; i++) {
      gl.enableVertexAttribArray(i);
      gl.vertexAttribPointer(i, 4, gl.FLOAT, false, DANMAKU_INSTANCE_BYTES, i * 16);
      gl.vertexAttribDivisor(i, 1);
    }
    gl.enableVertexAttribArray(4);
    gl.vertexAttribIPointer(4, 2, gl.UNSIGNED_INT, DANMAKU_INSTANCE_BYTES, 64);
    gl.vertexAttribDivisor(4, 1);
    this.pictureVao = gl.createVertexArray();
    gl.bindVertexArray(this.pictureVao);
    gl.bindBuffer(gl.ARRAY_BUFFER, this.pictureInstances);
    for (let i = 0; i < 3; i++) {
      gl.enableVertexAttribArray(i);
      gl.vertexAttribPointer(i, i === 2 ? 1 : 4, gl.FLOAT, false, 36, i * 16);
      gl.vertexAttribDivisor(i, 1);
    }
    gl.bindVertexArray(null);
    gl.pixelStorei(gl.UNPACK_ALIGNMENT, 1);
    this.width = 0;
    this.height = 0;
    this.uploads = 0;
    this.frames = 0;
    this.glyphs = 0;
  }
  program(v, f) {
    const g = this.gl,
      p = g.createProgram();
    for (const [type, source] of [
      [g.VERTEX_SHADER, v],
      [g.FRAGMENT_SHADER, f],
    ]) {
      const s = g.createShader(type);
      g.shaderSource(s, source);
      g.compileShader(s);
      if (!g.getShaderParameter(s, g.COMPILE_STATUS))
        throw new Error(g.getShaderInfoLog(s));
      g.attachShader(p, s);
      g.deleteShader(s);
    }
    g.linkProgram(p);
    if (!g.getProgramParameter(p, g.LINK_STATUS))
      throw new Error(g.getProgramInfoLog(p));
    return p;
  }
  texture(filter = this.gl.LINEAR) {
    const g = this.gl,
      t = g.createTexture();
    g.bindTexture(g.TEXTURE_2D, t);
    g.texParameteri(g.TEXTURE_2D, g.TEXTURE_MIN_FILTER, filter);
    g.texParameteri(g.TEXTURE_2D, g.TEXTURE_MAG_FILTER, filter);
    g.texParameteri(g.TEXTURE_2D, g.TEXTURE_WRAP_S, g.CLAMP_TO_EDGE);
    g.texParameteri(g.TEXTURE_2D, g.TEXTURE_WRAP_T, g.CLAMP_TO_EDGE);
    return t;
  }
  uniform(p, n, ...v) {
    const g = this.gl,
      l = g.getUniformLocation(p, n);
    if (v.length === 1) g.uniform1f(l, v[0]);
    else if (v.length === 2) g.uniform2f(l, ...v);
    else g.uniform4f(l, ...v);
  }
  bind(t, unit = 0) {
    const g = this.gl;
    g.activeTexture(g.TEXTURE0 + unit);
    g.bindTexture(g.TEXTURE_2D, t);
  }
  size(w, h, vw, vh) {
    this.pictureWidth = vw;
    this.pictureHeight = vh;
    this.canvas.width = w;
    this.canvas.height = h;
    const ratio = Math.min(w / vw, h / vh);
    this.width = Math.max(1, Math.round(vw * ratio));
    this.height = Math.max(1, Math.round(vh * ratio));
    this.x = Math.floor((w - this.width) / 2);
    this.y = Math.floor((h - this.height) / 2);
  }
  upload(frame) {
    const g = this.gl;
    this.video ??= this.texture();
    this.bind(this.video);
    g.texImage2D(g.TEXTURE_2D, 0, g.RGBA, g.RGBA, g.UNSIGNED_BYTE, frame);
    this.hasVideo = true;
  }
  clearVideo() {
    if (this.video) this.gl.deleteTexture(this.video);
    this.video = null;
    this.hasVideo = false;
  }
  begin(subtitleLayout = "picture") {
    this.outputSubtitles = subtitleLayout === "output";
    const g = this.gl;
    g.bindVertexArray(null);
    g.bindFramebuffer(g.FRAMEBUFFER, null);
    g.disable(g.SCISSOR_TEST);
    g.viewport(0, 0, this.canvas.width, this.canvas.height);
    g.clearColor(0, 0, 0, 1);
    g.clear(g.COLOR_BUFFER_BIT);
    g.viewport(this.x, this.y, this.width, this.height);
    g.disable(g.BLEND);
    if (this.hasVideo) this.draw(this.video, [0, 0, this.width, this.height]);
    g.enable(g.BLEND);
    g.blendEquation(g.FUNC_ADD);
    g.blendFunc(g.ONE, g.ONE_MINUS_SRC_ALPHA);
    this.frames++;
  }
  draw(texture, rect, color = null, viewport = this) {
    const g = this.gl,
      p = this.basic;
    g.useProgram(p);
    this.uniform(p, "resolution", viewport.width, viewport.height);
    this.uniform(p, "rect", ...rect);
    this.bind(texture);
    g.uniform1i(g.getUniformLocation(p, "image"), 0);
    g.uniform1i(g.getUniformLocation(p, "mode"), color ? 1 : 0);
    if (color) this.uniform(p, "color", ...color);
    g.drawArrays(g.TRIANGLES, 0, 6);
  }
  updateSubtitles(module, head, scale, change = 2) {
    updateSubtitleImages(this, module, head, scale, change);
  }
  createSubtitleImage(image) {
    this.gl.activeTexture(this.gl.TEXTURE0);
    image.texture = this.texture();
  }
  uploadSubtitlePixels(image, bytes, stride, allocate) {
    const g = this.gl;
    const { texture, width, height } = image;
    this.bind(texture);
    const channels = image.rgba ? 4 : 1;
    const format = image.rgba ? g.RGBA : g.RED;
    const padded = stride !== width * channels;
    if (padded) g.pixelStorei(g.UNPACK_ROW_LENGTH, stride / channels);
    try {
      if (allocate)
        g.texImage2D(g.TEXTURE_2D, 0, image.rgba ? g.RGBA8 : g.R8, width, height, 0, format, g.UNSIGNED_BYTE, bytes);
      else
        g.texSubImage2D(g.TEXTURE_2D, 0, 0, 0, width, height, format, g.UNSIGNED_BYTE, bytes);
    } finally {
      // Pixel-store state also applies to the next video and glyph upload.
      if (padded) g.pixelStorei(g.UNPACK_ROW_LENGTH, 0);
    }
  }
  releaseSubtitleImage(image) {
    this.gl.deleteTexture(image.texture);
  }
  clearSubtitles() {
    clearSubtitleImages(this);
  }
  subtitles() {
    if (!this.subtitleImages?.length) return;
    const viewport = this.outputSubtitles ? this.canvas : this;
    if (this.outputSubtitles) this.gl.viewport(0, 0, viewport.width, viewport.height);
    for (const image of this.subtitleImages)
      this.draw(image.texture, image.rect, image.rgba ? null : image.color, viewport);
  }
  danmaku(plan) {
    const g = this.gl,
      w = this.canvas.width,
      h = this.canvas.height;
    this.glyphs = plan.glyphs.length / 8;
    if (plan.fill) {
      for (const [texture, data] of [
        [this.fill, plan.fill],
        [this.outline, plan.outline],
      ]) {
        this.bind(texture);
        if (plan.x !== undefined)
          g.texSubImage2D(
            g.TEXTURE_2D,
            0,
            plan.x,
            plan.y,
            plan.width,
            plan.height,
            g.RED,
            g.UNSIGNED_BYTE,
            data,
          );
        else
          g.texImage2D(
            g.TEXTURE_2D,
            0,
            g.R8,
            plan.width,
            plan.height,
            0,
            g.RED,
            g.UNSIGNED_BYTE,
            data,
          );
      }
      this.uploads++;
    }
    if (plan.pictureAtlas) {
      this.bind(this.emoji);
      g.texImage2D(
        g.TEXTURE_2D,
        0,
        g.RGBA8,
        plan.pictureWidth,
        plan.pictureHeight,
        0,
        g.RGBA,
        g.UNSIGNED_BYTE,
        plan.pictureAtlas,
      );
    }
    if (!w || !h) return;
    const count = this.danmakuBatch.build(plan, w, h);
    if (!count && !plan.pictures?.length) return;
    g.viewport(0, 0, w, h);
    if (count) {
      this.uploadGlyphs(plan.glyphs);
      g.bindBuffer(g.ARRAY_BUFFER, this.instances);
      g.bufferData(
        g.ARRAY_BUFFER,
        this.danmakuBatch.f32,
        g.DYNAMIC_DRAW,
        0,
        count * (DANMAKU_INSTANCE_BYTES / 4),
      );
      const p = this.comment;
      g.useProgram(p);
      this.uniform(p, "resolution", w, h);
      this.bind(this.fill, 0);
      this.bind(this.outline, 1);
      g.uniform1i(g.getUniformLocation(p, "fillMask"), 0);
      g.uniform1i(g.getUniformLocation(p, "outlineMask"), 1);
      g.uniform1i(g.getUniformLocation(p, "glyphData"), 2);
      g.bindVertexArray(this.commentVao);
      g.drawArraysInstanced(g.TRIANGLE_STRIP, 0, 4, count);
      g.bindVertexArray(null);
    }
    if (plan.pictures?.length) {
      const p = this.picture;
      g.bindBuffer(g.ARRAY_BUFFER, this.pictureInstances);
      g.bufferData(g.ARRAY_BUFFER, plan.pictures, g.DYNAMIC_DRAW);
      g.useProgram(p);
      this.uniform(p, "resolution", w, h);
      this.bind(this.emoji, 0);
      g.uniform1i(g.getUniformLocation(p, "image"), 0);
      g.bindVertexArray(this.pictureVao);
      g.drawArraysInstanced(g.TRIANGLE_STRIP, 0, 4, plan.pictures.length / 9);
      g.bindVertexArray(null);
    }
  }

  uploadGlyphs(glyphs) {
    const g = this.gl;
    const width = GLYPHS_PER_ROW * 2;
    const rows = Math.ceil(this.glyphs / GLYPHS_PER_ROW);
    this.bind(this.glyphData, 2);
    if (rows > this.glyphRows) {
      this.glyphRows = 2 ** Math.ceil(Math.log2(rows));
      g.texImage2D(
        g.TEXTURE_2D, 0, g.RGBA32F, width, this.glyphRows,
        0, g.RGBA, g.FLOAT, null,
      );
    }
    // WebGL2 accepts a source element offset. Upload the last partial row
    // directly, without a padded copy or a new typed array per frame.
    const full = Math.floor(this.glyphs / GLYPHS_PER_ROW);
    if (full) {
      g.texSubImage2D(
        g.TEXTURE_2D, 0, 0, 0, width, full, g.RGBA, g.FLOAT, glyphs, 0,
      );
    }
    const tail = this.glyphs % GLYPHS_PER_ROW;
    if (tail) {
      g.texSubImage2D(
        g.TEXTURE_2D, 0, 0, full, tail * 2, 1, g.RGBA, g.FLOAT, glyphs, full * width * 4,
      );
    }
  }
  end() {}
  async setUpscaler(mode) {
    const requested = mode == null ? "off" : String(mode).trim().toLowerCase();
    if (requested === "off" || requested === "0") {
      return this.getUpscalerStatus();
    }
    throw new Error("Super-resolution requires the WebGPU renderer");
  }
  async loadUpscalerModel() {
    throw new Error("Super-resolution requires the WebGPU renderer");
  }
  clearUpscalerModel() {}
  getUpscalerStatus() {
    return {
      requestedMode: "off",
      activeBackend: "unsupported",
      supported: false,
      halfFloat: false,
      fallbackCount: 0,
      upscaledFrames: 0,
      lastError: null,
      availableModes: [],
    };
  }
  destroy() {
    this.clearVideo();
    this.clearSubtitles();
    const g = this.gl;
    for (const t of [
      this.fill,
      this.outline,
      this.glyphData,
      this.emoji,
    ])
      g.deleteTexture(t);
    for (const p of [this.basic, this.comment, this.picture])
      g.deleteProgram(p);
    g.deleteBuffer(this.instances);
    g.deleteBuffer(this.pictureInstances);
    g.deleteVertexArray(this.commentVao);
    g.deleteVertexArray(this.pictureVao);
  }
}
