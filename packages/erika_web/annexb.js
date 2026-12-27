// FFmpeg's extract_extradata filter returns start-code-delimited parameter
// sets for MPEG-TS. Without a WebCodecs description they belong in key chunks.
export function isAnnexB(data) {
  return data.length >= 4 && data[0] === 0 && data[1] === 0 &&
    (data[2] === 1 || (data[2] === 0 && data[3] === 1));
}

function* units(data, hevc) {
  let prefix = 0, payload = -1;
  for (let n = data.indexOf(1, 2); ; n = data.indexOf(1, n + 3)) {
    if (n >= 0 && (data[n - 1] !== 0 || data[n - 2] !== 0)) continue;
    let end = n < 0 ? data.length : n - 2;
    if (n >= 3 && data[n - 3] === 0) end--;
    if (payload >= 0 && payload + (hevc ? 2 : 1) < end) {
      const type = hevc ? (data[payload] >> 1) & 63 : data[payload] & 31;
      yield { type, prefix, payload, end };
    }
    if (n < 0) break;
    prefix = end;
    payload = n + 1;
  }
}

function parameterBit(type, hevc) {
  if (hevc) return type >= 32 && type <= 34 ? 1 << (type - 32) : 0;
  return type === 7 ? 1 : type === 8 ? 2 : 0;
}

// Read the first unescaped bytes of a parameter set without copying the
// entire NAL. The bytes published in the configuration stay escaped.
function rbspPrefix(data, start, end, count) {
  const out = new Uint8Array(count);
  let written = 0, zeros = 0;
  for (let i = start; i < end && written < count; ++i) {
    const byte = data[i];
    if (zeros === 2 && byte === 3) {
      zeros = 0;
      continue;
    }
    out[written++] = byte;
    zeros = byte === 0 ? zeros + 1 : 0;
  }
  return out.subarray(0, written);
}

// AVC starts with profile, constraints and level. For HEVC skip the two-byte
// NAL header and the first SPS byte to reach general_profile_tier_level.
function profileBytes(data, { payload, end }, hevc) {
  const count = hevc ? 12 : 3;
  const bytes = rbspPrefix(data, payload + (hevc ? 3 : 1), end, count);
  if (bytes.length !== count) throw new Error("Truncated Annex B sequence parameter set");
  return bytes;
}

export function annexBParameters(data, hevc) {
  let profile, mask = 0, size = 0;
  const parts = [];
  for (const unit of units(data, hevc)) {
    const bit = parameterBit(unit.type, hevc);
    if (!bit) continue;
    if (unit.type === (hevc ? 33 : 7)) profile ??= profileBytes(data, unit, hevc);
    mask |= bit;
    parts.push(data.subarray(unit.prefix, unit.end));
    size += unit.end - unit.prefix;
  }
  if (!profile || mask !== (hevc ? 7 : 3))
    throw new Error("Incomplete Annex B parameter sets");
  if (size === data.length) return { profile, headers: data };
  const headers = new Uint8Array(size);
  let offset = 0;
  for (const part of parts) {
    headers.set(part, offset);
    offset += part.length;
  }
  return { profile, headers };
}

export function annexBPacketGate(extra, hevc) {
  const { headers } = annexBParameters(extra, hevc);
  let waiting = true, leading = false;
  return (packet) => {
    const key = packet.type === "key";
    if (!key && !leading) return !waiting;
    const data = packet.data;
    let mask = 0, randomAccess = false, afterDelimiter = 0;
    for (const { type, end } of units(data, hevc)) {
      if (type === (hevc ? 35 : 9)) afterDelimiter = end;
      mask |= parameterBit(type, hevc);
      if (hevc ? type >= 16 && type <= 21 : type === 5) {
        randomAccess = true;
        break;
      }
      if (hevc && leading) {
        if (type === 8 || type === 9) return false; // RASL after random access
        if (type <= 31 && type !== 6 && type !== 7) leading = false;
      }
    }
    if (!randomAccess) {
      if (waiting) return false;
      // Demuxers can flag a recovery point which still requires references.
      if (key) packet.type = "delta";
      return true;
    }
    leading = hevc && waiting;
    waiting = false;
    if (mask !== (hevc ? 7 : 3)) {
      // Keep the access unit delimiter first. In-band parameter sets follow
      // the initial ones and can override them before the first coded slice.
      const prefixed = new Uint8Array(headers.length + data.length);
      prefixed.set(data.subarray(0, afterDelimiter));
      prefixed.set(headers, afterDelimiter);
      prefixed.set(data.subarray(afterDelimiter), afterDelimiter + headers.length);
      packet.data = prefixed;
    }
    return true;
  };
}

// The high-profile avcC extension comes from the first SPS. Only four
// unsigned Exp-Golomb fields and one optional flag are needed. Even at
// their maximum legal values these fit in 32 bits after profile/level.
function avcExtension(bytes) {
  let cursor = 24;
  const bit = () => (bytes[cursor >> 3] >> (7 - (cursor++ & 7))) & 1;
  function field() {
    let zeros = 0;
    while (zeros <= 5 && !bit()) zeros++;
    let value = 1;
    while (zeros-- > 0) value = value * 2 + bit();
    return value - 1;
  }
  const id = field(), chroma = field();
  if (chroma === 3) bit(); // separate_colour_plane_flag
  const lumaDepth = field(), chromaDepth = field();
  if (cursor > bytes.length * 8 || id > 31 || chroma > 3 || lumaDepth > 6 || chromaDepth > 6)
    return null;
  return [0xfc | chroma, 0xf8 | lumaDepth, 0xf8 | chromaDepth];
}

// Some WebCodecs decoders accept AVC configuration records more reliably
// than in-band Annex B headers. Fall back to Annex B if any record field
// cannot represent the stream without truncating a parameter set.
export function avcDescription(data) {
  const sps = [], pps = [], ext = [];
  let size = 7;
  for (const { type, payload, end } of units(data, false)) {
    const group = type === 7 ? sps : type === 8 ? pps : type === 13 ? ext : null;
    if (!group) continue;
    if (group.length >= (group === sps ? 31 : 255) || end - payload > 0xffff) return null;
    group.push(data.subarray(payload, end));
    size += 2 + end - payload;
  }
  if (!sps.length || !pps.length) return null;
  const header = rbspPrefix(sps[0], 1, sps[0].length, 7);
  if (header.length < 3) return null;
  const basic = [66, 77, 88].includes(header[0]);
  const extra = basic ? null : avcExtension(header);
  if (basic ? ext.length : !extra) return null;
  const out = new Uint8Array(size + (extra ? 4 : 0));
  out.set([1, header[0], header[1], header[2], 0xff]);
  let at = 5;
  function write(group, reserved = 0) {
    out[at++] = reserved | group.length;
    for (const nal of group) {
      out[at++] = nal.length >> 8;
      out[at++] = nal.length;
      out.set(nal, at);
      at += nal.length;
    }
  }
  write(sps, 0xe0);
  write(pps);
  if (extra) {
    out.set(extra, at);
    at += 3;
    write(ext);
  }
  return out;
}

// EncodedVideoChunk consumes the view synchronously before the next packet.
// Never modify borrowed FFmpeg data, and do not pin unusually large frames.
export function avcPacketGate() {
  let waiting = true;
  let scratch = new Uint8Array(0);
  return (packet) => {
    if (waiting && packet.type !== "key") return false;
    const data = packet.data;
    // A three-byte start code grows by one byte, at most once per four bytes.
    const bound = data.length + Math.ceil(data.length / 4);
    let out = scratch;
    if (out.length < bound) {
      out = new Uint8Array(Math.max(4096, bound));
      if (bound <= 2 * 1024 * 1024) scratch = out;
    }
    let written = 0, idr = false;
    for (const { type, payload, end } of units(data, false)) {
      const size = end - payload;
      out[written++] = size >>> 24;
      out[written++] = size >>> 16;
      out[written++] = size >>> 8;
      out[written++] = size;
      out.set(data.subarray(payload, end), written);
      written += size;
      if (type === 5) idr = true;
    }
    if (!written || (waiting && !idr)) return false;
    waiting = false;
    packet.type = idr ? "key" : "delta";
    packet.data = out.subarray(0, written);
    return true;
  };
}
