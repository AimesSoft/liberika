// Use the actual FFmpeg WASM demuxer with in-memory, seekable I/O.
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";

globalThis.self ??= globalThis;
const { default: createMedia } = await import("../../../target/web/media.js");
const wasmBinary = await readFile(new URL("../../../target/web/media.wasm", import.meta.url));

export async function openMedia(name, source) {
  const media = await createMedia({
    wasmBinary,
    printErr() {},
    readSource(offset, dest, length) {
      const bytes = source.subarray(offset, offset + length);
      media.HEAPU8.set(bytes, dest);
      return bytes.length;
    },
  });
  const call = (fn, types = [], args = []) => media.ccall(fn, "number", types, args, { async: true });
  assert.equal(await call("erika_open", ["number", "string"], [source.length, name]), 0);
  return { media, call };
}
