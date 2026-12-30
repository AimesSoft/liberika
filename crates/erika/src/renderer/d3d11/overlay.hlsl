struct VsIn {
    float2 position : POSITION;
    float2 texcoord : TEXCOORD0;
};

struct VsOut {
    float4 position : SV_Position;
    float2 texcoord : TEXCOORD0;
};

cbuffer OverlayConstants : register(b0) {
    float4 rect;
    float4 tex_rect;
    float2 viewport;
    uint overlay_mode;
    uint reserved0;
    float4 color;
    float4 ui_nits;
};

Texture2D overlayTex : register(t0);
SamplerState overlaySampler : register(s0);

// SDR keeps its existing gamma-space composition. For HDR10, ui_nits.y is
// the scene target's reference white, so return reference-linear values and
// let the final encode pass apply PQ after fixed-function alpha blending.
float3 sdr_ui_color_to_target_output(float3 rgb) {
    if (ui_nits.y > 0.0) {
        float3 linear_rgb = pow(max(rgb, float3(0.0, 0.0, 0.0)), float3(2.2, 2.2, 2.2));
        return linear_rgb * (max(ui_nits.x, 1.0) / max(ui_nits.y, 1.0));
    }
    return rgb;
}

VsOut overlay_vs_main(VsIn input) {
    float2 pixel = rect.xy + input.texcoord * rect.zw;
    float2 safe_viewport = max(viewport, float2(1.0, 1.0));
    float2 ndc = float2(
        pixel.x / safe_viewport.x * 2.0 - 1.0,
        1.0 - pixel.y / safe_viewport.y * 2.0
    );
    VsOut output;
    output.position = float4(ndc, 0.0, 1.0);
    output.texcoord = tex_rect.xy + input.texcoord * tex_rect.zw;
    return output;
}

float4 overlay_ps_main(VsOut input) : SV_Target {
    float4 sampled = overlayTex.Sample(overlaySampler, input.texcoord);
    if (overlay_mode == 1u) {
        float3 rgb = sdr_ui_color_to_target_output(color.rgb);
        return float4(rgb, color.a * sampled.r);
    }
    if (overlay_mode == 2u) {
        // Premultiplied, so the filter does not darken an emoji's edges.
        float3 rgb = sdr_ui_color_to_target_output(sampled.rgb / max(sampled.a, 0.0001));
        return float4(rgb, color.a * sampled.a);
    }
    sampled.rgb = sdr_ui_color_to_target_output(sampled.rgb);
    return sampled;
}
