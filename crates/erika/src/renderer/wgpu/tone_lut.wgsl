// Appended to the video shader only for devices supporting compute. Bake
// nonlinear RGB -> mapped IPT. The perceptual gamut table is sampled later,
// so it may finish asynchronously without forcing another dispatch here.
@group(0) @binding(5) var baked: texture_storage_3d<rgba32float, write>;

@compute @workgroup_size(4, 4, 4)
fn bake_color(@builtin(global_invocation_id) p: vec3<u32>) {
    let size = textureDimensions(baked);
    if (any(p >= size)) {
        return;
    }
    let signal = vec3<f32>(p) / vec3<f32>(size - vec3<u32>(1u));
    let ipt = mapped_ipt(signal_to_nits(signal));
    textureStore(baked, p, vec4<f32>(ipt, 1.0));
}

@group(1) @binding(0) var tone_lut: texture_3d<f32>;

fn table_ipt(signal: vec3<f32>) -> vec3<f32> {
    // Conversion from limited-range YCbCr and SR can produce super-whites.
    // Negative inputs already clamp to zero when decoding the transfer.
    if (any(signal > vec3<f32>(1.0))) {
        return mapped_ipt(signal_to_nits(signal));
    }
    // Tetrahedral interpolation uses four exact loads. In particular the
    // neutral axis interpolates between neutral points only, avoiding a
    // colored fringe where bright hues roll off at different rates.
    let end = vec3<i32>(textureDimensions(tone_lut, 0)) - vec3<i32>(1);
    let x = max(signal, vec3<f32>(0.0)) * vec3<f32>(end);
    let base = min(vec3<i32>(x), end - vec3<i32>(1));
    let f = x - vec3<f32>(base);
    let hi = max(f.r, max(f.g, f.b));
    let lo = min(f.r, min(f.g, f.b));
    let mid = max(min(f.r, f.g), min(max(f.r, f.g), f.b));
    let i = base + select(vec3<i32>(0), vec3<i32>(1), f >= vec3<f32>(hi));
    let j = base + select(vec3<i32>(0), vec3<i32>(1), f > vec3<f32>(lo));
    return (1.0 - hi) * textureLoad(tone_lut, base, 0).rgb
        + (hi - mid) * textureLoad(tone_lut, i, 0).rgb
        + (mid - lo) * textureLoad(tone_lut, j, 0).rgb
        + lo * textureLoad(tone_lut, base + vec3<i32>(1), 0).rgb;
}

@fragment
fn erika_lut_video_fragment(in: VertexOut) -> @location(0) vec4<f32> {
    let signal = video_signal(in);
    let nits = gamut_from_ipt(table_ipt(signal.rgb));
    return final_output(output_color(nits), signal.a);
}
