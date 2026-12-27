// Per-instance layout mirrors OverlayUniforms. One texture can hold many
// ordered libass tiles or color glyphs without a uniform bind per quad.
struct OverlayInstance {
    @location(0) rect: vec4<f32>,
    @location(1) tex_rect: vec4<f32>,
    @location(2) viewport: vec2<f32>,
    @location(3) mode_encoding: vec2<u32>,
    @location(4) color: vec4<f32>,
};

@group(0) @binding(1) var overlay_texture: texture_2d<f32>;
@group(0) @binding(2) var overlay_sampler: sampler;

struct VertexOut {
    @builtin(position) position: vec4<f32>,
    @location(0) tex_coord: vec2<f32>,
    @location(1) @interpolate(flat) mode_encoding: vec2<u32>,
    @location(2) @interpolate(flat) color: vec4<f32>,
};

@vertex
fn erika_overlay_vertex(@builtin(vertex_index) vertex_id: u32, instance: OverlayInstance) -> VertexOut {
    // SwiftShader GLES 3.0 cannot reliably index local arrays by vertex id.
    let unit = vec2<f32>(f32(vertex_id & 1u), f32((vertex_id >> 1u) & 1u));
    let pixel = instance.rect.xy + unit * instance.rect.zw;
    let ndc = vec2<f32>(
        pixel.x / max(instance.viewport.x, 1.0) * 2.0 - 1.0,
        1.0 - pixel.y / max(instance.viewport.y, 1.0) * 2.0,
    );
    var color = instance.color;
    if (instance.mode_encoding.x == 1u) {
        // ASS colors are constant across a quad. Transfer and primaries
        // conversion need not run at every covered pixel.
        color = vec4<f32>(ui_rgb(color.rgb, instance.mode_encoding.y), color.a);
    }
    return VertexOut(
        vec4<f32>(ndc, 0.0, 1.0),
        instance.tex_rect.xy + unit * instance.tex_rect.zw,
        instance.mode_encoding,
        color,
    );
}

@fragment
fn erika_overlay_fragment(in: VertexOut) -> @location(0) vec4<f32> {
    let sampled = textureSample(overlay_texture, overlay_sampler, in.tex_coord);
    if (in.mode_encoding.x == 1u) {
        return vec4<f32>(in.color.rgb, in.color.a * sampled.r);
    }
    if (in.mode_encoding.x == 2u) {
        // Unpremultiply before converting the filtered color glyph.
        let straight = sampled.rgb / max(sampled.a, 0.0001);
        return vec4<f32>(ui_rgb(straight, in.mode_encoding.y), in.color.a * sampled.a);
    }
    return vec4<f32>(ui_rgb(sampled.rgb, in.mode_encoding.y), sampled.a);
}
