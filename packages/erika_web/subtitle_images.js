// One slot per ordered subtitle image. The textures own the pixels after upload.
// Never retain a WASM heap view across a call that may grow memory or render
// another subtitle frame.
function trim(renderer, images, keep = 0) {
  while (images.length > keep) renderer.releaseSubtitleImage(images.pop());
}

export function clearSubtitleImages(renderer) {
  trim(renderer, renderer.subtitleImages);
  const cache = renderer.subtitleMaskCache;
  if (cache) {
    for (const images of cache.saved.values()) trim(renderer, images);
    renderer.subtitleMaskCache = null;
  }
}

// libass renders a few different subpixel masks during movement. The
// pinned Web build assigns a key only after a complete ordered mask list
// recurs. Other builds keep using one set of textures.
function selectImages(renderer, media, change) {
  let cache = renderer.subtitleMaskCache;
  if (cache && cache.media !== media) {
    clearSubtitleImages(renderer);
    cache = null;
    change = 2;
  }
  const key = media._erika_subtitle_mask_key?.() || 0;
  if (!cache) {
    if (key) renderer.subtitleMaskCache = { media, key, saved: new Map() };
    return change;
  }
  if (key === cache.key) return key ? 1 : change;
  const hit = cache.saved.get(key);
  if (hit) cache.saved.delete(key);
  if (cache.key) {
    cache.saved.set(cache.key, renderer.subtitleImages);
    // Match WEB_MASK_SLOTS, including the current frame.
    if (cache.saved.size >= 8) {
      const oldest = cache.saved.keys().next().value;
      trim(renderer, cache.saved.get(oldest));
      cache.saved.delete(oldest);
    }
    renderer.subtitleImages = hit || [];
  } else if (hit) {
    trim(renderer, renderer.subtitleImages);
    renderer.subtitleImages = hit;
  }
  cache.key = key;
  return hit ? 1 : 2;
}

export function updateSubtitleImages(renderer, media, head, scale, change) {
  try {
    if (!head) {
      const address = media._erika_subtitle_bitmaps?.();
      if (!address) return clearSubtitleImages(renderer);
      if (renderer.subtitleMaskCache) clearSubtitleImages(renderer);
      return syncBitmaps(renderer, media.HEAPU8, address);
    }
    syncImages(renderer, media, head, scale, selectImages(renderer, media, change));
  } catch (error) {
    // A partial upload must never be reused as a complete previous frame.
    clearSubtitleImages(renderer);
    throw error;
  }
}

function imageSlot(renderer, index, width, height, rgba, heap, ptr, length, stride, upload) {
  const images = renderer.subtitleImages;
  let image = images[index];
  const allocate = !image || image.width !== width || image.height !== height || image.rgba !== rgba;
  if (allocate) {
    const params = new Float32Array(8);
    if (image) renderer.releaseSubtitleImage(image);
    images[index] = image = {
      width, height, rgba, params,
      rect: params.subarray(0, 4), color: params.subarray(4),
    };
    renderer.createSubtitleImage(image);
  }
  // A recycled address never implies identical pixels. Only a live mask
  // key or an explicit position/tint-only result can skip this upload.
  if (allocate || upload)
    renderer.uploadSubtitlePixels(image, heap.subarray(ptr, ptr + length), stride, allocate);
  return image;
}

// WebBitmapView from subtitle_bitmap.h. No heap views survive this call.
// Bitmap subtitles already have a pixel grid. Supersampling and font scale
// apply to text only. Fit the entire authored canvas in the chosen viewport.
function syncBitmaps(renderer, heap, address) {
  const header = new Uint32Array(heap.buffer, address, 3);
  const [sourceWidth, sourceHeight, count] = header;
  if (count > 64) throw new Error("Invalid bitmap subtitle count");
  const planes = new Int32Array(heap.buffer, address + 12, 5 * count);
  const { width, height } = renderer.outputSubtitles ? renderer.canvas : renderer;
  const cw = sourceWidth || renderer.pictureWidth || width;
  const ch = sourceHeight || renderer.pictureHeight || height;
  const factor = Math.min(width / cw, height / ch);
  const left = (width - cw * factor) / 2;
  const top = (height - ch * factor) / 2;
  for (let i = 0; i < count; ++i) {
    const at = i * 5;
    const w = planes[at + 2], h = planes[at + 3], ptr = planes[at + 4];
    const length = w * h * 4;
    if (ptr <= 0 || w <= 0 || h <= 0 || length > heap.length - ptr)
      throw new Error("Invalid bitmap subtitle pixels");
    const image = imageSlot(renderer, i, w, h, true, heap, ptr, length, w * 4, true);
    image.rect[0] = left + planes[at] * factor;
    image.rect[1] = top + planes[at + 1] * factor;
    image.rect[2] = w * factor;
    image.rect[3] = h * factor;
    // A negative alpha selects the premultiplied RGBA path in WGSL.
    image.color[3] = -1;
    renderer.updateSubtitleParams?.(image);
  }
  trim(renderer, renderer.subtitleImages, count);
}

function syncImages(renderer, media, head, scale, change) {
  const images = renderer.subtitleImages;
  let count = 0, visited = 0;
  for (let p = head; p; p = media._erika_image_next(p)) {
    if (++visited > 8192) throw new Error("Too many libass images");
    const w = media._erika_image_width(p);
    const h = media._erika_image_height(p);
    if (w === 0 || h === 0) continue;
    const stride = media._erika_image_stride(p);
    const ptr = media._erika_image_data(p);
    // libass guarantees only the visible width of the last row.
    const length = (h - 1) * stride + w;
    if (!Number.isInteger(w) || w < 0 || !Number.isInteger(h) || h < 0 ||
        !Number.isInteger(stride) || stride < w || !Number.isInteger(ptr) ||
        ptr <= 0 || length > media.HEAPU8.length - ptr)
      throw new Error("Invalid libass bitmap");

    const image = imageSlot(renderer, count, w, h, false, media.HEAPU8, ptr, length, stride, change !== 1);
    const x = media._erika_image_x(p);
    const y = media._erika_image_y(p);
    const c = media._erika_image_color(p) >>> 0;
    if (x !== image.x || y !== image.y || c !== image.tint || scale !== image.scale) {
      image.x = x;
      image.y = y;
      image.scale = scale;
      image.tint = c;
      const v = image.params;
      v[0] = x / scale;
      v[1] = y / scale;
      v[2] = w / scale;
      v[3] = h / scale;
      v[4] = (c >>> 24) / 255;
      v[5] = ((c >>> 16) & 255) / 255;
      v[6] = ((c >>> 8) & 255) / 255;
      v[7] = 1 - (c & 255) / 255;
      renderer.updateSubtitleParams?.(image);
    }
    count++;
  }
  trim(renderer, images, count);
}
