// Run after building and serving target/web. Install playwright in a disposable
// tools directory; PLAYWRIGHT_MODULE can point at its index.mjs.
import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { writeFile } from "node:fs/promises";
const playwright = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
const base = process.env.ERIKA_WEB_URL || "http://127.0.0.1:18765";
const engine = process.env.ERIKA_WEB_ENGINE || "chromium";
assert.ok(["chromium", "firefox", "webkit"].includes(engine), "Unknown ERIKA_WEB_ENGINE");
const browser = await playwright[engine].launch({
  headless: true,
  ...(engine === "chromium" && {
    channel: process.env.ERIKA_BROWSER_CHANNEL || "chrome",
  }),
});
const page = await browser.newPage({ viewport: { width: 1280, height: 900 } }),
  errors = [],
  requests = [],
  softwareRequests = [],
  fontRequests = [];
page.on("pageerror", (e) => errors.push(String(e)));
page.on("request", (r) => {
  if (new URL(r.url()).pathname.endsWith("/software.wasm")) softwareRequests.push(r.url());
  if (new URL(r.url()).pathname.endsWith("/subfont.ttf"))
    fontRequests.push(r.url());
  if (r.url().includes("/fixtures/"))
    requests.push({ url: r.url(), range: r.headers().range });
});
const report = { engine, browser: await browser.version() };
const deadline = setTimeout(() => {
  console.error("Browser regression deadline exceeded");
  browser.close();
}, 90000);
page.on("console", (m) => {
  if (m.type() === "error") console.error(m.text());
});
try {
  await page.goto(base);
  await page.waitForFunction(
    () =>
      window.player &&
      document.querySelector("#status").textContent.includes("请选择"),
    null,
    { timeout: 60000 },
  );
  await page.evaluate(() => {
    window.engineErrors = [];
    player.addEventListener("log", (e) => console.log(e.detail));
    player.addEventListener("error", (e) =>
      engineErrors.push(String(e.detail)),
    );
  });
  await page.locator("#file").setInputFiles("target/web/fixtures/test.mkv");
  await page.waitForFunction(() => player.info, null, { timeout: 30000 });
  assert.equal(await page.evaluate(() => player.info.backend), "webcodecs");
  assert.equal(await page.evaluate(() => player.info.audioBackend), "webcodecs");
  assert.equal(softwareRequests.length, 0, "native playback must not fetch software.wasm");
  const activeRenderer = await page.evaluate(() => player.renderer);
  assert.ok(
    activeRenderer === "webgpu" || activeRenderer === "webgl2",
    `unexpected renderer: ${activeRenderer}`,
  );
  report.renderer = activeRenderer;
  if (activeRenderer === "webgpu") {
    const srModes = await page.evaluate(async () => {
      const results = [];
      for (const mode of ["fsr1", "anime4k_s"]) {
        results.push(await player.setUpscaler(mode));
      }
      return results;
    });
    report.upscalerInit = srModes;
    assert.equal(srModes[0].activeBackend, "compute");
    assert.equal(srModes[1].activeBackend, "compute");
  }
  await page.evaluate(async () => {
    await player.addDanmaku(
      JSON.stringify(
        Array.from({ length: 2000 }, (_, i) => ({
          time: i * 0.03,
          text: ["白色 White", "红色 Red", "黑色 Black"][i % 3] + i,
          color: ["#ffffff", "#ff0000", "#000000"][i % 3],
        })),
      ),
    );
  });
  // File selection is automated. Start audio from a trusted input event.
  await page.locator("#play").click();
  await page.waitForFunction(
    () =>
      player.currentTime > 1 &&
      player.stats.glyphs > 0 &&
      player.stats.subtitleImages > 0,
    null,
    { timeout: 15000 },
  );
  const before = await page.evaluate(() => ({
    ...player.stats,
    wall: performance.now(),
  }));
  await page.waitForTimeout(1000);
  const after = await page.evaluate(() => ({
    ...player.stats,
    wall: performance.now(),
  }));
  report.playback = { before, after };
  if (activeRenderer === "webgpu") {
    assert.ok(
      after.upscaler && after.upscaler.upscaledFrames > 0,
      `expected WebGPU SR upscaled frames, got ${JSON.stringify(after.upscaler)}`,
    );
    await page.evaluate(() => player.setUpscaler("off"));
  }
  assert.ok(after.decodedVideo > before.decodedVideo);
  assert.ok(after.decodedAudio > before.decodedAudio);
  assert.ok(after.time > before.time);
  assert.ok(after.maxVideoQueue <= 32);
  await page.evaluate(() => player.pause());
  const paused = await page.evaluate(() => player.currentTime);
  await page.waitForTimeout(150);
  assert.equal(await page.evaluate(() => player.currentTime), paused);
  const uploads = await page.evaluate(() => player.stats.atlasUploads);
  await page.evaluate(async () => {
    for (let i = 0; i < 30; i++) {
      await player.configureDanmaku({ opacity: 0.25 + i / 60 });
      await new Promise((r) => setTimeout(r, 16));
    }
  });
  await page.waitForTimeout(300);
  assert.equal(await page.evaluate(() => player.stats.atlasUploads), uploads);
  assert.ok((await page.evaluate(() => player.stats.glyphs)) > 0);
  await page.evaluate(async () => {
    for (let i = 0; i < 30; i++) {
      await player.configureDanmaku({ fontSize: 20 + i });
      await new Promise((r) => setTimeout(r, 16));
    }
  });
  await page.waitForTimeout(400);
  assert.ok((await page.evaluate(() => player.stats.glyphs)) > 0);
  await page.screenshot({ path: "target/web-tests/browser-local.png" });
  console.log("stage: seek 7");
  await page.evaluate(() => player.seek(7));
  await page.waitForFunction(
    () => player.stats.time === 7 && player.stats.subtitleImages > 0,
    null,
    { timeout: 10000 },
  );
  assert.equal(await page.evaluate(() => player.currentTime), 7);
  console.log("stage: disable subtitle");
  await page.evaluate(() => player.selectSubtitle(null));
  await page.waitForFunction(() => player.stats.subtitleImages === 0);
  console.log("stage: external subtitle");
  await page.evaluate(() =>
    player.addSubtitle("1\n00:00:00,000 --> 00:00:12,000\n外部 SRT 字幕\n"),
  );
  await page.waitForFunction(() => player.stats.subtitleImages > 0);
  await page.evaluate(() =>
    player.configureSubtitles({ supersampling: false }),
  );
  console.log("stage: rate");
  await page.evaluate(() => player.setRate(1.5));
  await page.evaluate(() => player.play());
  await page.waitForFunction(() => player.currentTime > 8, null, {
    timeout: 8000,
  });
  await page.evaluate(() => player.pause());
  console.log("stage: subtitle cue transition without seek");
  await page.evaluate(async () => {
    const embedded = player.info.tracks.find(
      (t) => t.type === "subtitle" && t.codec === "ass",
    );
    await player.selectSubtitle(embedded.id);
    await player.seek(0.5);
    await player.play();
  });
  await page.waitForFunction(() => player.currentTime > 6.5, null, {
    timeout: 30000,
  });
  const yellowPixels = await page.evaluate(async () => {
    const img = await createImageBitmap(await player.capture(640));
    const canvas = document.createElement("canvas");
    canvas.width = img.width;
    canvas.height = img.height;
    const context = canvas.getContext("2d", { willReadFrequently: true });
    context.drawImage(img, 0, 0);
    const y0 = Math.floor(canvas.height * 0.88),
      y1 = Math.floor(canvas.height * 0.98);
    const { data } = context.getImageData(
      0,
      y0,
      canvas.width,
      Math.max(1, y1 - y0),
    );
    let count = 0;
    for (let i = 0; i < data.length; i += 4)
      if (data[i] > 150 && data[i + 1] > 150 && data[i + 2] < 110) count++;
    return count;
  });
  assert.ok(
    yellowPixels > 30,
    `second cue (yellow) not rendered after boundary: ${yellowPixels} yellow pixels`,
  );
  await page.evaluate(() => player.pause());
  console.log("stage: long cues");
  // Paused seeks into embedded cues that began long before the read-back
  // window: the first seek after opening, a forward seek past libass's prune
  // delay, and a backward seek to a cue pruned since then.
  await page.evaluate(async (url) => {
    await player.open(await (await fetch(url)).blob());
    window.subtitleRegions = async (barsOnly = false) => {
      const bitmap = await createImageBitmap(await player.capture(640));
      const { width, height } = bitmap;
      if (barsOnly && height !== 640) {
        bitmap.close();
        return null; // ResizeObserver hasn't reached the worker yet.
      }
      const canvas = new OffscreenCanvas(width, height),
        context = canvas.getContext("2d");
      context.drawImage(bitmap, 0, 0);
      bitmap.close();
      const lit = (top, bottom) => {
        const data = context.getImageData(0, top, width, bottom - top).data;
        let count = 0;
        for (let i = 0; i < data.length; i += 4)
          if (data[i] + data[i + 1] + data[i + 2] > 300) count++;
        return count > 0;
      };
      // A centered 16:9 picture on a 640 square leaves 140 pixels above and below.
      const band = barsOnly ? 140 : Math.round(height / 3);
      return { top: lit(0, band), bottom: lit(height - band, height) };
    };
  }, base + "/fixtures/long-cues.mkv");
  // The 1–85 s top cue is known before the 4–18 s bottom packet arrives.
  // Its cached end must not hide the new cue, whose ASS transform fades
  // it in from 5 to 5.8 s without another cue boundary or a seek.
  await page.evaluate(() => player.play());
  await page.waitForFunction(() => player.currentTime > 2);
  assert.deepEqual(await page.evaluate(() => subtitleRegions()), { top: true, bottom: false });
  await page.waitForFunction(() => player.currentTime > 6.5);
  assert.deepEqual(await page.evaluate(() => subtitleRegions()), { top: true, bottom: true });
  await page.evaluate(() => player.pause());
  const longCues = [];
  for (const [seconds, expected] of [
    [15, { top: true, bottom: true }],
    [80, { top: true, bottom: false }],
    [16, { top: true, bottom: true }],
  ]) {
    const shown = await page.evaluate(
      async ([seconds, expected]) => {
        await player.seek(seconds);
        let shown;
        for (let i = 0; i < 50; i++) {
          shown = await subtitleRegions();
          if (shown.top === expected.top && shown.bottom === expected.bottom) break;
          await new Promise((r) => setTimeout(r, 100));
        }
        return shown;
      },
      [seconds, expected],
    );
    longCues.push({ seconds, ...shown });
    assert.deepEqual(shown, expected, `subtitles on screen after a seek to ${seconds} s`);
  }
  await page.waitForFunction(() => player.stats.subtitleIndexing === false);
  report.longCues = longCues;
  console.log("stage: subtitle layout while paused");
  await page.evaluate(async () => {
    player.canvas.style.width = player.canvas.style.height = "640px";
    for (let i = 0; i < 60; i++) {
      await new Promise(requestAnimationFrame);
      if ((await subtitleRegions(true)) !== null) return;
    }
    throw new Error("Timed out resizing the subtitle canvas");
  });
  report.subtitleLayout = [];
  for (const layout of ["picture", "output", "picture"]) {
    const regions = await page.evaluate(async (layout) => {
      await player.setSubtitleLayout(layout);
      return {
        bars: await subtitleRegions(true),
        outerThirds: await subtitleRegions(),
        playing: player.playing,
      };
    }, layout);
    const inBars = layout === "output";
    assert.deepEqual(regions, {
      bars: { top: inBars, bottom: inBars },
      outerThirds: { top: true, bottom: true },
      playing: false,
    }, `paused subtitle pixels under ${layout} layout`);
    report.subtitleLayout.push({ layout, ...regions.bars });
  }
  await page.evaluate(() => {
    player.canvas.style.width = player.canvas.style.height = "";
  });
  console.log("stage: embedded text tracks");
  report.textTracks = [];
  for (const [file, codecs] of [
    ["text-tracks.mkv", ["subrip", "webvtt"]],
    ["text-tracks.mp4", ["mov_text"]],
  ]) {
    const opened = await page.evaluate(async (url) => {
      const info = await player.open(await (await fetch(url)).blob());
      const tracks = info.tracks.filter((t) => t.subtitleSupported);
      return {
        codecs: tracks.map((t) => t.codec),
        active: info.subtitleTrack,
        ids: tracks.map((t) => t.id),
        options: document.querySelectorAll("#tracks option").length,
      };
    }, base + "/fixtures/" + file);
    assert.deepEqual(opened.codecs, codecs);
    assert.equal(opened.active, opened.ids[0]);
    assert.equal(opened.options, codecs.length + 1);
    const visible = async (time, expected) => {
      await page.waitForFunction(
        ({ time, expected }) => player.stats.time === time &&
          !player.stats.subtitleIndexing && (player.stats.subtitleImages > 0) === expected,
        { time, expected }, { timeout: 6000 },
      );
      const shown = await page.evaluate(() => subtitleRegions());
      assert.equal(shown.bottom, expected, file + " at " + time);
      assert.equal(shown.top, false);
    };
    await page.evaluate(() => player.seek(25));
    await visible(25, true);
    assert.equal(await page.evaluate(async () => {
      try {
        await player.selectSubtitle(player.info.videoTrack);
        return false;
      } catch {
        return player.info.subtitleTrack;
      }
    }), opened.ids[0]);
    await visible(25, true);
    if (codecs.length === 2) {
      await page.evaluate((id) => player.selectSubtitle(id), opened.ids[1]);
      await visible(25, false);
      await page.evaluate(() => player.seek(54));
      await visible(54, true);
      await page.evaluate((id) => player.selectSubtitle(id), opened.ids[0]);
      await visible(54, false);
    }
    await page.evaluate(() => player.seek(75));
    await visible(75, true);
    await page.evaluate(() => player.seek(36));
    await visible(36, false);
    await page.evaluate(() => player.seek(20));
    await visible(20, true);
    assert.equal(await page.evaluate(() => player.playing), false);
    if (codecs.length === 2) {
      // The non-default WebVTT track should win when its language matches.
      const selected = await page.evaluate(async (url) => {
        const info = await player.open(await (await fetch(url)).blob(), {
          preferredSubtitleLanguages: ["ja"],
        });
        return info.subtitleTrack;
      }, base + "/fixtures/" + file);
      assert.equal(selected, opened.ids[1]);
      await page.evaluate(() => player.seek(54));
      await visible(54, true);
    }
    report.textTracks.push(opened.codecs);
  }
  console.log("stage: embedded bitmap tracks");
  const bitmapTracks = await page.evaluate(async (url) => {
    const info = await player.open(await (await fetch(url)).blob());
    window.bitmapPixels = async () => {
      const frame = await createImageBitmap(await player.capture(640));
      const ctx = new OffscreenCanvas(frame.width, frame.height).getContext("2d");
      const scale = Math.min(frame.width / 320, frame.height / 180);
      const left = (frame.width - 320 * scale) / 2;
      const top = (frame.height - 180 * scale) / 2;
      ctx.drawImage(frame, 0, 0);
      frame.close();
      const rgb = (x, y) => [...ctx.getImageData(left + x * scale, top + y * scale, 1, 1).data].slice(0, 3);
      return [rgb(44, 144), rgb(84, 144), rgb(200, 66), rgb(240, 66)];
    };
    return info.tracks.filter((t) => t.subtitleSupported).map(({id, codec}) => ({id, codec}));
  }, base + "/fixtures/bitmap-tracks.mkv");
  report.bitmapTracks = bitmapTracks.map((t) => t.codec);
  assert.deepEqual(report.bitmapTracks, ["hdmv_pgs_subtitle", "dvd_subtitle", "dvb_subtitle"]);
  for (const {id, codec} of bitmapTracks) {
    await page.evaluate((id) => player.selectSubtitle(id), id);
    for (const time of [64, 68, 22, 40, 43, 49, 12]) {
      await page.evaluate((time) => player.seek(time), time);
      const visible = time < 39 || time === 43 || time === 64;
      await page.waitForFunction(({time, visible}) =>
        player.stats.time === time && !player.stats.subtitleIndexing &&
        player.stats.subtitleImages === Number(visible), {time, visible}, {timeout: 8000});
      const pixels = await page.evaluate(() => bitmapPixels());
      const left = time === 43 ? 2 : 0;
      for (let i = 0; i < pixels.length; ++i) {
        const [r, g, b] = pixels[i];
        const label = codec + " at " + time + " " + pixels;
        if (visible && i === left) {
          assert.ok(time === 43 ? b > 220 && r < 10 : r > 220 && b < 10, label);
        } else if (visible && i === left + 1) {
          assert.ok(g >= 110 && g <= 150 && r < 10 && b < 10, label);
        } else {
          assert.ok(Math.max(r, g, b) < 10, label);
        }
      }
    }
    await page.evaluate(() => player.selectSubtitle(null));
    await page.waitForFunction(() => player.stats.subtitleImages === 0);
  }
  console.log("stage: software decoding");
  report.software = {};
  for (const file of ["xvid.avi", "mjpeg.avi", "mpeg2.avi", "mp2.avi", "dts.avi", "mixed-audio.mkv"]) {
    console.log("fallback", file);
    const mixed = file === "mixed-audio.mkv";
    const info = await page.evaluate(async (url) => {
      const info = await player.open(await (await fetch(url)).blob());
      await player.setRate(1);
      await player.play();
      return { video: info.backend, audio: info.audioBackend };
    }, base + "/fixtures/" + file);
    assert.equal(info.video, mixed ? "webcodecs" : "ffmpeg-wasm");
    assert.equal(info.audio, file === "xvid.avi" ? "webcodecs" : "ffmpeg-wasm");
    await page.waitForFunction(() => player.currentTime > 0.5 && player.stats.hasVideo &&
      player.stats.decodedVideo > 6 && player.stats.decodedAudio > 12, null, { timeout: 10000 });
    const result = await page.evaluate(async (mixed) => {
      await player.pause();
      await player.seek(1.5);
      const image = await createImageBitmap(await player.capture(160));
      const ctx = new OffscreenCanvas(1, 1).getContext("2d");
      ctx.drawImage(image, 0, 0, 1, 1);
      image.close();
      const rgb = Array.from(ctx.getImageData(0, 0, 1, 1).data.slice(0, 3));
      const backends = [];
      if (mixed) {
        const unsupported = player.info.tracks.find((t) => t.codec === "wavpack").id;
        let rejected = false;
        try { await player.selectAudio(unsupported); } catch { rejected = true; }
        if (!rejected) throw new Error("Unsupported audio track was selected");
        await player.capture(160);
        const pcm = player.info.audioTrack;
        const aac = player.info.tracks.find((t) => t.codec === "aac").id;
        for (const id of [aac, null, pcm]) {
          await player.selectAudio(id);
          backends.push(player.info.audioBackend);
        }
      }
      await player.play();
      return { rgb, backends };
    }, mixed);
    assert.ok(result.rgb.some((value) => value > 20), file + " captured a black frame");
    if (mixed) assert.deepEqual(result.backends, ["webcodecs", null, "ffmpeg-wasm"]);
    await page.waitForFunction(() => player.currentTime > 1.8 && player.stats.presentedVideoTime >= 1.5,
      null, { timeout: 10000 });
    await page.evaluate(() => player.pause());
    report.software[file] = { ...info, ...result };
  }
  await assert.rejects(page.evaluate(async (url) => player.open(await (await fetch(url)).blob()),
    base + "/fixtures/cover.m4a"), /No video track/);
  assert.equal(softwareRequests.length, 1, "reuse the decoder module across tracks and opens");
  console.log("stage: MPEG-TS");
  report.transportStreams = [];
  const transport = ["avc-adts.ts", "long-gop.ts", "open-gop.ts"];
  // Availability of HEVC in WebCodecs depends on the OS, driver and browser.
  if (existsSync("target/web/fixtures/hevc.ts") && await page.evaluate(async () => {
    for (const hardwareAcceleration of ["prefer-hardware", "no-preference"]) {
      const config = { codec: "hvc1.1.6.L60.90", codedWidth: 320, codedHeight: 180, hardwareAcceleration };
      if ((await VideoDecoder.isConfigSupported(config)).supported) return true;
    }
    return false;
  })) transport.push("hevc.ts");
  for (const file of transport) {
    console.log("transport", file);
    const withAudio = file === "avc-adts.ts";
    const tracks = await page.evaluate(async (url) => {
      const info = await player.open(await (await fetch(url)).blob());
      await player.setRate(1);
      await player.seek(0);
      await player.play();
      const audio = info.tracks.find((t) => t.id === info.audioTrack);
      return { decoder: info.decoder, sampleRate: audio?.sampleRate, channels: audio?.channels };
    }, base + "/fixtures/" + file);
    assert.match(tracks.decoder, file === "hevc.ts" ? /^hvc1\./ : /^avc1\./);
    if (withAudio) {
      assert.equal(tracks.sampleRate, 48000);
      assert.equal(tracks.channels, 1);
    }
    await page.waitForFunction((audio) =>
      player.stats.hasVideo && player.currentTime > 0.75 &&
        (!audio || player.stats.decodedAudio > 16), withAudio, { timeout: 10000 });
    const previous = await page.evaluate(() => player.stats);
    await page.evaluate(() => player.seek(8));
    await page.waitForFunction(({ audio, previous }) =>
      player.currentTime > 8.75 && player.stats.time > 8 && player.stats.hasVideo &&
      player.stats.decodedVideo > previous.decodedVideo &&
      (!audio || player.stats.decodedAudio > previous.decodedAudio),
      { audio: withAudio, previous }, { timeout: 10000 });
    await page.evaluate(() => player.pause());
    if (file === "long-gop.ts") {
      const samples = await page.evaluate(async () => {
        const pixel = async () => {
          const image = await createImageBitmap(await player.capture(192));
          const context = new OffscreenCanvas(1, 1).getContext("2d");
          context.drawImage(image, -Math.floor(image.width / 2), -Math.floor(image.height / 2));
          image.close();
          return context.getImageData(0, 0, 1, 1).data[2];
        };
        const out = [];
        for (const t of [13, 1, 9]) {
          await player.seek(t);
          const immediate = await pixel();
          const deadline = performance.now() + 5000;
          while (player.stats.presentedVideoTime !== t && performance.now() < deadline)
            await new Promise(requestAnimationFrame);
          out.push({ t, immediate, settled: await pixel(), pts: player.stats.presentedVideoTime });
        }
        return out;
      });
      for (const { t, immediate, settled, pts } of samples) {
        assert.equal(pts, t);
        assert.ok(Math.abs(immediate - settled) <= 1, "captured the previous position");
      }
      assert.ok(samples[0].immediate > samples[2].immediate + 16);
      assert.ok(samples[2].immediate > samples[1].immediate + 32);
      report.pausedSeekPixels = samples;
    }
    report.transportStreams.push(tracks);
  }
  console.log("stage: remote");
  // Remote MKV is over 8 MiB and must use HTTP ranges, including seeks.
  await page.evaluate((url) => player.open(url), base + "/fixtures/test.mkv");
  await page.evaluate(() => player.setRate(1));
  await page.evaluate(() => player.play());
  await page.waitForFunction(
    () => player.stats.decodedVideo > 0 && player.currentTime > 0.5,
    null,
    { timeout: 10000 },
  );
  await page.evaluate(() => player.seek(10));
  await page.waitForFunction(() => player.currentTime > 10.5, null, {
    timeout: 10000,
  });
  await page.waitForFunction(
    () => !player.playing && player.currentTime >= 12,
    null,
    { timeout: 10000 },
  );
  report.remote = await page.evaluate(() => ({
    time: player.currentTime,
    stats: player.stats,
  }));
  await page.evaluate((url) => player.open(url), base + "/fixtures/test.webm");
  await page.evaluate(() => player.play());
  await page.waitForFunction(
    () => player.currentTime > 1 && player.stats.hasVideo,
    null,
    { timeout: 10000 },
  );
  report.webm = await page.evaluate(() => ({
    info: player.info,
    stats: player.stats,
  }));
  // This source has no font attachment: both text backends must work using
  // the one font embedded in Rust, including after the previous media closes.
  assert.ok(!report.webm.info.tracks.some((track) => track.type === "attachment"));
  await page.evaluate(async () => {
    await player.addSubtitle("1\n00:00:00,000 --> 00:00:12,000\n共享回退字体：字幕 日本語\n");
    await player.addDanmaku('[{"time":0,"text":"共享回退字体：弹幕 日本語","type":"top"}]');
  });
  await page.waitForFunction(
    () => player.stats.subtitleImages > 0 && player.stats.glyphs > 0,
    null,
    { timeout: 10000 },
  );
  report.sharedFont = await page.evaluate(() => ({ ...player.stats }));
  await page.evaluate(() => player.pause());
  await page.screenshot({ path: "target/web-tests/browser-webm.png" });
  console.log("stage: audio tail");
  await page.evaluate(
    (url) => player.open(url),
    base + "/fixtures/audio-tail.mp4",
  );
  await page.evaluate(() => player.play());
  await page.waitForFunction(() => player.currentTime > 3, null, {
    timeout: 10000,
  });
  await page.evaluate(() => player.selectAudio(null));
  assert.equal(await page.evaluate(() => player.info.audioTrack), null);
  await page.evaluate(() => player.selectAudio(1));
  assert.equal(await page.evaluate(() => player.info.audioTrack), 1);
  await page.evaluate(() => player.pause());
  // The audio device drives the clock, so playback must also cross places
  // where the selected track has no packets, without stalling or stepping back.
  console.log("stage: audio holes");
  report.audioHoles = await page.evaluate(async (base) => {
    const play = async (file, from, to, rate = 1) => {
      if (file) await player.open(base + "/fixtures/" + file);
      await player.setRate(rate);
      await player.seek(from);
      const times = [], deadline = performance.now() + 5000;
      await player.play();
      while (performance.now() < deadline && player.currentTime < to) {
        times.push(player.currentTime);
        await new Promise((resolve) => setTimeout(resolve, 20));
      }
      const reached = player.currentTime;
      await player.pause();
      let back = 0;
      for (let i = 1; i < times.length; i++) back = Math.max(back, times[i - 1] - times[i]);
      return { from, to, rate, reached, back };
    };
    return [
      await play("audio-hole.mkv", 0.6, 1.8), // into the hole
      await play(null, 2.5, 3.2), // no audio within reach
      await play(null, 4.4, 5.6), // back out of it
      await play(null, 0.6, 2.6, 2),
      await play(null, 4, 6, 2),
      await play("audio-tail.mp4", 2, 2.7), // past the last audio packet
      await play(null, 4.2, 4.8), // EOF without any audio
    ];
  }, base);
  for (const run of report.audioHoles) {
    assert.ok(run.reached >= run.to, `clock stalled: ${JSON.stringify(run)}`);
    assert.ok(run.back < 0.25, `clock stepped back: ${JSON.stringify(run)}`);
  }
  await page.evaluate(() => player.setRate(1));
  report.advancedDanmaku = await page.evaluate(renderAdvancedDanmaku, activeRenderer);
  const [start, held, elbow, down, last, expired, replay] = report.advancedDanmaku;
  assert.ok(start.width > 20 && start.height > start.width);
  assert.equal(start.left, held.left);
  assert.equal(start.top, held.top);
  assert.equal(elbow.left - start.left, 100);
  assert.equal(elbow.top, start.top);
  assert.equal(down.left, elbow.left);
  assert.equal(down.top - elbow.top, 100);
  assert.equal(last.top - elbow.top, 200);
  assert.ok(start.light > held.light && held.light > elbow.light);
  assert.ok(elbow.light > down.light && down.light > last.light && last.light > 0);
  assert.equal(expired.light, 0);
  assert.deepEqual(replay, elbow);
  report.errors = await page.evaluate(() => engineErrors);
  assert.deepEqual(report.errors, []);
  assert.deepEqual(errors, []);
  report.fontRequests = fontRequests;
  assert.deepEqual(fontRequests, [], "fallback font must not be downloaded separately");
  await page.evaluate(() => player.destroy());
  report.ranges = requests.filter((r) => r.range);
  assert.ok(report.ranges.length > 2);
  report.passed = true;
} finally {
  clearTimeout(deadline);
  await writeFile(
    "target/web-tests/browser-report.json",
    JSON.stringify(report, null, 2),
  );
  await browser.close();
}
console.log(JSON.stringify(report, null, 2));

// Read the renderer's final pixels. The input file uses the 545×388 player
// grid, so the comment moves by exactly 100 pixels per second.
async function renderAdvancedDanmaku(backend) {
  const core = await import("./erika_core.js");
  await core.default();
  const w = 545, h = 388;
  const canvas = new OffscreenCanvas(w, h);
  const renderer = backend === "webgpu"
    ? await (await import("./renderer_webgpu.js")).WebGpuRenderer.create(canvas)
    : new (await import("./renderer.js")).Renderer(canvas);
  const read = new OffscreenCanvas(w, h).getContext("2d", { willReadFrequently: true });
  const engine = new core.WebDanmaku();
  async function sample(t) {
    renderer.begin();
    const frame = engine.frameForRenderer(t, w, h, 1, performance.now());
    renderer.danmaku(frame);
    renderer.end();
    // WebKit can reuse the same canvas snapshot within one task. Read each
    // sample after its GPU submission instead of sampling the first image seven times.
    if (renderer.device) await renderer.device.queue.onSubmittedWorkDone();
    read.clearRect(0, 0, w, h);
    read.drawImage(canvas, 0, 0);
    const pixels = read.getImageData(0, 0, w, h).data;
    let left = w, right = 0, top = h, bottom = 0, light = 0;
    for (let i = 0; i < w * h; ++i) {
      const value = pixels[4 * i];
      if (value <= 16) continue;
      light += value;
      const x = i % w, y = Math.floor(i / w);
      left = Math.min(left, x);
      top = Math.min(top, y);
      right = Math.max(right, x);
      bottom = Math.max(bottom, y);
    }
    return { left, top, width: right - left, height: bottom - top, light };
  }
  try {
    renderer.size(w, h, w, h);
    engine.configure('{"fontSize":20}', 0);
    engine.load('<d p="0,7,25,16777215,1291190667,0,x,7">[10,20,"1-0.5",4,"LLLLLLLL/nLL",90,0,20,30,3000,500,true,"",1,"M120,50L220,50L220,250"]</d>');
    const samples = [];
    for (const t of [0, 0.5, 1.5, 2.5, 3.5, 4, 1.5]) samples.push(await sample(t));
    return samples;
  } finally {
    engine.free();
    renderer.destroy();
  }
}
