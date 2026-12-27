import test from "node:test";
import assert from "node:assert/strict";
import { Renderer } from "../renderer.js";
import { mockSubtitleImage } from "./subtitle-image.mjs";

function createMockWebGL2() {
  let nextId = 1;
  let currentProgram = null;
  let currentFramebuffer = null;
  let currentViewport = [0, 0, 0, 0];
  let currentScissor = [0, 0, 0, 0];
  const draws = [];
  const texAllocations = [];
  const bufferUploads = [];
  const textureUploads = [];
  const programs = [];

  const gl = {
    VERTEX_SHADER: 0x8b31,
    FRAGMENT_SHADER: 0x8b30,
    COMPILE_STATUS: 0x8b81,
    LINK_STATUS: 0x8b82,
    TEXTURE_2D: 0x0de1,
    TEXTURE_MIN_FILTER: 0x2801,
    TEXTURE_MAG_FILTER: 0x2800,
    TEXTURE_WRAP_S: 0x2802,
    TEXTURE_WRAP_T: 0x2803,
    LINEAR: 0x2601,
    NEAREST: 0x2600,
    TRIANGLE_STRIP: 0x0005,
    RGBA32F: 0x8814,
    UNSIGNED_INT: 0x1405,
    CLAMP_TO_EDGE: 0x812f,
    TEXTURE0: 0x84c0,
    ARRAY_BUFFER: 0x8892,
    DYNAMIC_DRAW: 0x88e8,
    FLOAT: 0x1406,
    UNPACK_ALIGNMENT: 0x0cf5,
    UNPACK_ROW_LENGTH: 0x0cf2,
    FRAMEBUFFER: 0x8d40,
    COLOR_ATTACHMENT0: 0x8ce0,
    FRAMEBUFFER_COMPLETE: 0x8cd5,
    SCISSOR_TEST: 0x0c11,
    COLOR_BUFFER_BIT: 0x4000,
    BLEND: 0x0be2,
    FUNC_ADD: 0x8006,
    MAX: 0x8008,
    ONE: 1,
    ONE_MINUS_SRC_ALPHA: 0x0303,
    TRIANGLES: 0x0004,
    RGBA: 0x1908,
    RGBA8: 0x8058,
    R8: 0x8229,
    RED: 0x1903,
    UNSIGNED_BYTE: 0x1401,

    createProgram() {
      const program = { id: nextId++, uniforms: new Map(), shaders: [] };
      programs.push(program);
      return program;
    },
    createShader(type) {
      return { id: nextId++, type, source: "" };
    },
    shaderSource(shader, source) {
      shader.source = source;
    },
    compileShader() {},
    getShaderParameter() {
      return true;
    },
    getShaderInfoLog() {
      return "";
    },
    attachShader(program, shader) {
      program.shaders.push(shader);
    },
    deleteShader() {},
    linkProgram() {},
    getProgramParameter() {
      return true;
    },
    getProgramInfoLog() {
      return "";
    },
    createTexture() {
      return { id: nextId++ };
    },
    bindTexture() {},
    texParameteri() {},
    activeTexture() {},
    createFramebuffer() {
      return { id: nextId++ };
    },
    bindFramebuffer(_target, fb) {
      currentFramebuffer = fb;
    },
    framebufferTexture2D() {},
    checkFramebufferStatus() {
      return gl.FRAMEBUFFER_COMPLETE;
    },
    createBuffer() {
      return { id: nextId++ };
    },
    bindBuffer() {},
    bufferData(target, data, usage, start = 0, length = data.length) {
      bufferUploads.push(data.slice(start, start + length));
    },
    createVertexArray() {
      return { id: nextId++ };
    },
    bindVertexArray() {},
    enableVertexAttribArray() {},
    vertexAttribPointer() {},
    vertexAttribIPointer() {},
    vertexAttribDivisor() {},
    pixelStorei() {},
    disable() {},
    enable() {},
    clearColor() {},
    clear() {},
    blendEquation() {},
    blendFunc() {},
    viewport(x, y, w, h) {
      currentViewport = [x, y, w, h];
    },
    scissor(x, y, w, h) {
      currentScissor = [x, y, w, h];
    },
    useProgram(program) {
      currentProgram = program;
    },
    getUniformLocation(program, name) {
      return { program, name };
    },
    uniform1i(loc, value) {
      if (loc) loc.program.uniforms.set(loc.name, [value]);
    },
    uniform1f(loc, value) {
      if (loc) loc.program.uniforms.set(loc.name, [value]);
    },
    uniform2f(loc, a, b) {
      if (loc) loc.program.uniforms.set(loc.name, [a, b]);
    },
    uniform4f(loc, a, b, c, d) {
      if (loc) loc.program.uniforms.set(loc.name, [a, b, c, d]);
    },
    texImage2D(_target, _level, internalFormat, width, height) {
      texAllocations.push({ internalFormat, width, height });
    },
    texSubImage2D(_target, _level, x, y, width, height, format, type, data, offset) {
      textureUploads.push({ x, y, width, height, format, type, data, offset });
    },
    drawArrays(mode, first, count) {
      draws.push({
        kind: "arrays",
        mode,
        first,
        count,
        program: currentProgram,
        framebuffer: currentFramebuffer,
        viewport: [...currentViewport],
        scissor: [...currentScissor],
        uniforms: new Map(
          Array.from(currentProgram.uniforms.entries(), ([k, v]) => [k, [...v]]),
        ),
      });
    },
    drawArraysInstanced(mode, first, count, instanceCount) {
      draws.push({
        kind: "instanced",
        mode,
        first,
        count,
        instanceCount,
        program: currentProgram,
        framebuffer: currentFramebuffer,
        viewport: [...currentViewport],
        scissor: [...currentScissor],
        uniforms: new Map(
          Array.from(currentProgram.uniforms.entries(), ([k, v]) => [k, [...v]]),
        ),
      });
    },
    deleteTexture() {},
    deleteProgram() {},
    deleteFramebuffer() {},
    deleteBuffer() {},
    deleteVertexArray() {},
  };

  const canvas = {
    width: 0,
    height: 0,
    getContext(kind) {
      return kind === "webgl2" ? gl : null;
    },
  };
  return { canvas, gl, draws, texAllocations, bufferUploads, textureUploads };
}

function makeGroup(start, count) {
  return [
    start,
    count,
    1, 1, 1, 1,
    0, 0, 0, 1,
    0, 0, 0, 0.5,
    1, 1,
  ];
}

test("video and subtitles stay in the picture while danmaku spans pillarbox bars", () => {
  const { canvas, draws, texAllocations, bufferUploads } = createMockWebGL2();
  const renderer = new Renderer(canvas);
  renderer.size(1600, 720, 1280, 720);
  assert.equal(renderer.width, 1280);
  assert.equal(renderer.height, 720);
  assert.equal(renderer.x, 160);
  assert.equal(renderer.y, 0);

  renderer.hasVideo = true;
  renderer.begin();
  renderer.subtitleImages = [
    { texture: { id: 999 }, rect: [10, 20, 200, 40], color: [1, 1, 1, 1] },
  ];
  renderer.subtitles();

  assert.equal(draws.length, 2);
  // Video and subtitle draws stay in the aspect-fit picture viewport.
  for (const draw of draws) {
    assert.deepEqual(draw.viewport, [160, 0, 1280, 720]);
    assert.deepEqual(draw.uniforms.get("resolution"), [1280, 720]);
  }

  // Two glyphs placed wholly inside the left (x < 160) and right (x > 1440) bars.
  renderer.danmaku({
    glyphs: new Float32Array([
      12, 30, 80, 24, 0, 0, 0.1, 0.1,
      1500, 30, 80, 24, 0.1, 0, 0.1, 0.1,
    ]),
    groups: new Float32Array([...makeGroup(0, 1), ...makeGroup(1, 1)]),
    pictures: new Float32Array(0),
  });

  assert.ok(
    !texAllocations.some((t) => t.width === 1600 && t.height === 720),
    "comment masks should not allocate a canvas-sized texture",
  );
  const comments = draws.filter((d) => d.program === renderer.comment);
  assert.equal(comments.length, 1);
  assert.equal(comments[0].instanceCount, 2);
  assert.equal(comments[0].framebuffer, null);
  assert.deepEqual(comments[0].viewport, [0, 0, 1600, 720]);
  assert.deepEqual(comments[0].uniforms.get("resolution"), [1600, 720]);
  const instances = bufferUploads.at(-1);
  assert.equal(instances.length, 40);
  // Both bars remain drawable. The last pixel includes the shadow offset.
  assert.deepEqual([...instances.slice(0, 4)], [12, 30, 81, 25]);
  assert.deepEqual([...instances.slice(20, 24)], [1500, 30, 81, 25]);
  renderer.destroy();
});

test("emoji-only danmaku uses the full canvas viewport across letterbox bars", () => {
  const { canvas, draws, bufferUploads } = createMockWebGL2();
  const renderer = new Renderer(canvas);
  renderer.size(1280, 1000, 1280, 720);
  assert.equal(renderer.x, 0);
  assert.equal(renderer.y, 140);

  renderer.hasVideo = true;
  renderer.begin();
  renderer.danmaku({
    glyphs: new Float32Array(0),
    groups: new Float32Array(0),
    pictures: new Float32Array([
      40, 20, 32, 32, 0, 0, 1, 1, 0.9,
      80, 20, 32, 32, 0, 0, 1, 1, 0.8,
    ]),
  });

  const pictureDraws = draws.filter((d) => d.program === renderer.picture);
  assert.equal(pictureDraws.length, 1);
  assert.equal(pictureDraws[0].framebuffer, null);
  assert.deepEqual(pictureDraws[0].viewport, [0, 0, 1280, 1000]);
  assert.deepEqual(pictureDraws[0].uniforms.get("resolution"), [1280, 1000]);
  assert.equal(pictureDraws[0].instanceCount, 2);
  assert.deepEqual([...bufferUploads.at(-1).slice(0, 4)], [40, 20, 32, 32]);
  assert.deepEqual([...bufferUploads.at(-1).slice(9, 13)], [80, 20, 32, 32]);
  renderer.destroy();
});

test("WebGL glyph data spans rows and reuses texture storage for smaller frames", () => {
  const { canvas, gl, draws, texAllocations, textureUploads } = createMockWebGL2();
  const renderer = new Renderer(canvas);
  renderer.size(1920, 1080, 1920, 1080);
  for (const count of [1025, 1024, 8, 2049]) {
    renderer.begin();
    const glyphs = new Float32Array(count * 8);
    for (let i = 0; i < count; i++) {
      glyphs.set([i % 1024, 8, 4, 6, 0, 0, 1, 1], i * 8);
    }
    textureUploads.length = 0;
    renderer.danmaku({ glyphs, groups: new Float32Array(makeGroup(0, count)) });
    const expected = {
      1025: [[0, 2048, 1, 0], [1, 2, 1, 8192]],
      1024: [[0, 2048, 1, 0]],
      8: [[0, 16, 1, 0]],
      2049: [[0, 2048, 2, 0], [2, 2, 1, 16384]],
    }[count];
    assert.deepEqual(textureUploads.map(t => [t.y, t.width, t.height, t.offset]), expected);
    assert.ok(textureUploads.every(t => t.data === glyphs && t.type === gl.FLOAT));
  }
  assert.deepEqual(texAllocations.map(t => [t.width, t.height]), [[2048, 2], [2048, 4]]);
  assert.equal(draws.length, 4);
  assert.ok(draws.every(draw => draw.program === renderer.comment && draw.kind === "instanced"));
  renderer.destroy();
});

test("WebGL changes the subtitle viewport without stretching video", () => {
  const { canvas, draws } = createMockWebGL2();
  const renderer = new Renderer(canvas);
  renderer.size(640, 640, 1920, 1080);
  renderer.hasVideo = true;
  renderer.subtitleImages = [
    { texture: { id: 991 }, rect: [10, 560, 220, 35], color: [1, 1, 1, 1] },
  ];
  for (const layout of ["picture", "output", "picture"]) {
    renderer.begin(layout);
    renderer.subtitles();
    const picture = [0, 140, 640, 360];
    const target = layout === "output" ? [0, 0, 640, 640] : picture;
    assert.deepEqual(draws.at(-2).viewport, picture);
    assert.deepEqual(draws.at(-1).viewport, target);
    assert.deepEqual(draws.at(-1).uniforms.get("resolution"), target.slice(2));
  }
});

test("WebGL2 keeps mask storage, respects stride and resets unpack state on failure", () => {
  const { canvas, gl } = createMockWebGL2();
  const renderer = new Renderer(canvas);
  const module = mockSubtitleImage();
  const events = [];
  gl.pixelStorei = (parameter, value) => {
    assert.equal(parameter, gl.UNPACK_ROW_LENGTH);
    events.push(value);
  };
  gl.texImage2D = (...args) => {
    const bytes = args.at(-1);
    assert.equal(bytes.buffer, module.HEAPU8.buffer);
    assert.equal(bytes.length, 8);
    events.push("allocate");
  };
  gl.texSubImage2D = (...args) => events.push(["replace", args.at(-1)[0]]);
  gl.deleteTexture = () => events.push("delete");
  renderer.updateSubtitles(module, 1, 2);
  const [slot] = renderer.subtitleImages;
  assert.deepEqual([...slot.rect], [-1, 5, 1.5, 1]);
  module._erika_image_x = () => 42;
  module._erika_image_color = () => 0x00ff00ff;
  renderer.updateSubtitles(module, 1, 1, 1);
  assert.equal(renderer.subtitleImages[0], slot);
  assert.deepEqual([...slot.rect], [42, 10, 3, 2]);
  assert.deepEqual([...slot.color], [0, 1, 0, 0]);
  // A reused WASM address does not imply identical pixels.
  module.HEAPU8[1] = 8;
  renderer.updateSubtitles(module, 1, 1, 2);
  assert.deepEqual(events, [5, "allocate", 0, 5, ["replace", 8], 0]);

  gl.texSubImage2D = () => { throw new Error("upload failed"); };
  assert.throws(() => renderer.updateSubtitles(module, 1, 1), /upload failed/);
  assert.deepEqual(events.slice(-3), [5, 0, "delete"]);
  assert.equal(renderer.subtitleImages.length, 0);
  renderer.updateSubtitles(module, 1, 1, 1);
  assert.deepEqual(events.slice(-3), [5, "allocate", 0]);
  renderer.updateSubtitles(module, 0, 1);
  assert.equal(events.at(-1), "delete");
  renderer.destroy();
});

test("WebGL2 rejects invalid image ranges and discards a partially updated list", () => {
  const { canvas } = createMockWebGL2();
  const renderer = new Renderer(canvas);
  const module = mockSubtitleImage();
  module._erika_image_next = (p) => p === 1 ? 2 : 0;
  for (const stride of [2, 6, NaN]) {
    module._erika_image_stride = (p) => p === 1 ? 5 : stride;
    assert.throws(() => renderer.updateSubtitles(module, 1, 1), /Invalid libass bitmap/);
    assert.equal(renderer.subtitleImages.length, 0);
  }
  renderer.destroy();
});

test("clearing WebGL video releases its texture and allows a new frame", () => {
  const { canvas, gl } = createMockWebGL2();
  const renderer = new Renderer(canvas);
  const deleted = [];
  gl.deleteTexture = (texture) => deleted.push(texture);
  renderer.upload({});
  const first = renderer.video;
  renderer.clearVideo();
  renderer.clearVideo();
  assert.deepEqual(deleted, [first]);
  assert.equal(renderer.hasVideo, false);
  renderer.upload({});
  assert.ok(renderer.hasVideo && renderer.video && renderer.video !== first);
  const second = renderer.video;
  renderer.destroy();
  assert.ok(deleted.includes(second));
});
