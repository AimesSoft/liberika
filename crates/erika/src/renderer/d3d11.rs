use std::ffi::c_void;
use std::mem;
use std::ptr;
use std::time::{Duration, Instant};

use ::windows::Win32::Foundation::{HMODULE, HWND};
use ::windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use ::windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_10_0,
    D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
    D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D_SRV_DIMENSION_TEXTURE2DARRAY, ID3DBlob,
};
use ::windows::Win32::Graphics::Direct3D11::{
    D3D11_ASYNC_GETDATA_DONOTFLUSH, D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_RENDER_TARGET,
    D3D11_BIND_SHADER_RESOURCE, D3D11_BLEND_DESC, D3D11_BLEND_INV_SRC_ALPHA, D3D11_BLEND_ONE,
    D3D11_BLEND_OP_ADD, D3D11_BLEND_SRC_ALPHA, D3D11_BOX, D3D11_BUFFER_DESC,
    D3D11_COLOR_WRITE_ENABLE_ALL, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_INPUT_ELEMENT_DESC,
    D3D11_INPUT_PER_VERTEX_DATA, D3D11_QUERY_DESC, D3D11_QUERY_EVENT,
    D3D11_RENDER_TARGET_BLEND_DESC, D3D11_RESOURCE_MISC_SHARED, D3D11_SAMPLER_DESC,
    D3D11_SDK_VERSION, D3D11_SHADER_RESOURCE_VIEW_DESC, D3D11_SHADER_RESOURCE_VIEW_DESC_0,
    D3D11_SUBRESOURCE_DATA, D3D11_TEX2D_ARRAY_SRV, D3D11_TEX2D_SRV, D3D11_TEXTURE2D_DESC,
    D3D11_TEXTURE3D_DESC, D3D11_USAGE_DEFAULT, D3D11_VIEWPORT, D3D11CreateDevice, ID3D11BlendState,
    ID3D11Buffer, ID3D11ComputeShader, ID3D11Device, ID3D11DeviceContext, ID3D11InputLayout,
    ID3D11Multithread, ID3D11PixelShader, ID3D11Query, ID3D11RenderTargetView, ID3D11Resource,
    ID3D11SamplerState, ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader,
};
use ::windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
    DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_COLOR_SPACE_TYPE, DXGI_FORMAT,
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_FORMAT_P010, DXGI_FORMAT_R8_UNORM,
    DXGI_FORMAT_R8G8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM,
    DXGI_FORMAT_R16_UNORM, DXGI_FORMAT_R16G16_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT,
    DXGI_FORMAT_R32G32_FLOAT, DXGI_SAMPLE_DESC,
};
use ::windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_WAS_STILL_DRAWING, DXGI_HDR_METADATA_HDR10,
    DXGI_HDR_METADATA_TYPE_HDR10, DXGI_HDR_METADATA_TYPE_NONE, DXGI_OUTPUT_DESC1,
    DXGI_PRESENT_DO_NOT_WAIT, DXGI_PRESENT_PARAMETERS, DXGI_SCALING_STRETCH,
    DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIAdapter, IDXGIDevice,
    IDXGIFactory2, IDXGIOutput6, IDXGISwapChain1, IDXGISwapChain3, IDXGISwapChain4,
};
use ::windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
use ::windows::core::{BOOL, IUnknown, Interface, PCSTR};

use crate::core::{
    ColorPrimaries, FlutterTextureKind, LumaUpscalerBackendStatus, PlatformSurface, PlayerError,
    PlayerVideoFrame, RenderFrameContext, RendererBackend, RendererResourceStats,
    RendererRuntimeStats, Result, SurfaceMetrics, TransferFunction, WgpuSurfaceKind,
};
use crate::danmaku::{DanmakuAtlasUpdate, DanmakuColorAtlas, DanmakuGlyphAtlas, DanmakuRenderPlan};
use crate::ffmpeg::{Frame, PlanarFrame, PlanarPixelFormat};
use crate::overlay::OverlayFrame;
use crate::renderer::d3d11_sr::{D3d11Fsr1, UpscaledLuma};
use crate::renderer::d3d11_sr_select::{D3d11Upscaler, SrAccelerator};
use crate::renderer::d3d11_vsr::{D3d11VideoSuperResolution, VsrColorSpace, VsrMatrix, VsrOutput};
use crate::renderer::gamut::{
    GamutLutParams, LUT_SIZE_C, LUT_SIZE_H, LUT_SIZE_I,
    texture::{Packing, TextureCache},
};
use crate::renderer::metal::{MetalRendererConfig, VideoAlphaMode};
use crate::renderer::output::{
    ActiveOutputEncoding, OutputFallbackReason, OutputRuntimeStatus, OutputSurfaceFormat,
};
use crate::renderer::pipeline::{
    Chromaticity, LumaUpscalerMode, PrimariesCoordinates, SourceColorState, TargetColorState,
    UpscalerCapabilities, UpscalerDescriptor, UpscalerFamily, VideoRenderPipeline, VideoUniforms,
    primaries_coordinates,
};
use crate::renderer::post_process::{
    PostProcessRuntimeInfo, PostProcessShader, PostProcessStage, PostProcessUniforms,
};
use crate::renderer::presentation::PresentationLayout;
use crate::renderer::sr::reference::LumaRange;
use crate::subtitle::AssColor;

mod alpha_atlas;
mod capture;
mod danmaku;
mod p010_upload;
mod post_process;
mod video_cache;
use danmaku::{D3d11DanmakuBatch, D3d11DanmakuDraws, D3d11DanmakuPipeline};
use post_process::D3d11PostProcess;

/// Probes upscaler and post-processing capabilities for the default Windows
/// DXGI adapter when no D3D11 device has been created yet.
pub fn probe_default_upscalers() -> UpscalerCapabilities {
    capabilities_for_vendor(crate::renderer::d3d11_vsr::probe_default_vendor())
}

fn capabilities_for_vendor(
    vendor: Option<crate::renderer::d3d11_vsr::VsrVendor>,
) -> UpscalerCapabilities {
    let mut modes = UpscalerCapabilities::bundled_portable_modes();
    if let Some(vendor) = vendor {
        modes.push(UpscalerDescriptor::for_mode_named(
            LumaUpscalerMode::PlatformVideo,
            vendor.display_name(),
        ));
    }
    UpscalerCapabilities {
        modes,
        supports_custom_network: true,
        supports_post_process: true,
    }
}

const SDR_SWAPCHAIN_FORMAT: DXGI_FORMAT = DXGI_FORMAT_B8G8R8A8_UNORM;
const HDR10_SWAPCHAIN_FORMAT: DXGI_FORMAT = DXGI_FORMAT_R10G10B10A2_UNORM;
const DISPLAY_HDR_PROBE_INTERVAL: Duration = Duration::from_millis(500);
const SHADER_SOURCE: &[u8] = br#"
struct VsIn {
    float2 position : POSITION;
    float2 texcoord : TEXCOORD0;
};

struct VsOut {
    float4 position : SV_Position;
    float2 texcoord : TEXCOORD0;
};

struct DoviUniforms {
    float4 dovi_flags;
    float4 dovi_pivots[6];
    float4 dovi_bounds[3];
    float4 dovi_coefficients[24];
    float4 dovi_mmr[144];
    float4 dovi_nonlinear_matrix[3];
    float4 dovi_nonlinear_offset;
    float4 dovi_lms_matrix[3];
};

cbuffer VideoConstants : register(b0) {
    uint is_p010;
    uint full_range;
    uint source_transfer;
    uint target_transfer;
    uint tone_map;
    uint edr_output;
    uint input_mode;
    uint scene_linear;
    float4 nits;
    float4 luma_coefficients;
    float4 gamut_matrix_rows[3];
    float4 ipt_matrix_rows[9];
    float4 tone_map_extra;
    float4 tone_map_coeffs;
    uint gamut_lut_enabled;
    uint gamut_primaries;
    uint gamut_reserved0;
    uint gamut_reserved1;
    DoviUniforms dovi;
    // xy scales native/packed luma coordinates; zw scales native chroma.
    // D3D11VA textures can be allocation-aligned beyond the visible frame.
    float4 texture_scales;
};

Texture2D lumaTex : register(t0);
Texture2D chromaTex : register(t1);
Texture3D gamutLut : register(t2);
SamplerState videoSampler : register(s0);

float source_peak_nits() {
    return max(nits.x, 1.0);
}

float target_peak_nits() {
    return max(nits.y, 1.0);
}

float source_reference_white_nits() {
    return max(nits.z, 1.0);
}

float target_reference_white_nits() {
    return max(nits.w, 1.0);
}

float pq_eotf(float encoded) {
    const float m1 = 0.1593017578125;
    const float m2 = 78.84375;
    const float c1 = 0.8359375;
    const float c2 = 18.8515625;
    const float c3 = 18.6875;
    float p = pow(max(encoded, 0.0), 1.0 / m2);
    float num = max(p - c1, 0.0);
    float den = max(c2 - c3 * p, 0.000001);
    return pow(num / den, 1.0 / m1);
}

float pq_inverse_eotf(float normalized_nits) {
    const float m1 = 0.1593017578125;
    const float m2 = 78.84375;
    const float c1 = 0.8359375;
    const float c2 = 18.8515625;
    const float c3 = 18.6875;
    float p = pow(clamp(normalized_nits, 0.0, 1.0), m1);
    return pow((c1 + c2 * p) / max(1.0 + c3 * p, 0.000001), m2);
}

// BT.2100 HLG inverse OETF: nonlinear signal E' to scene linear light in
// [0, 1]. Mirrors the Rust reference implementation in
// `renderer/pipeline.rs` tests (`hlg_inverse_oetf`).
float hlg_inverse_oetf(float encoded) {
    const float a = 0.17883277;
    const float b = 0.28466892;
    const float c = 0.55991073;
    float e = max(encoded, 0.0);
    if (e <= 0.5) {
        return e * e / 3.0;
    }
    return (exp((e - c) / a) + b) / 12.0;
}

float3 transfer_to_source_reference_linear(float3 rgb_in) {
    float3 rgb = max(rgb_in, float3(0.0, 0.0, 0.0));
    if (source_transfer == 3u) {
        const float pq_absolute_peak_nits = 10000.0;
        return float3(pq_eotf(rgb.r), pq_eotf(rgb.g), pq_eotf(rgb.b))
            * (pq_absolute_peak_nits / source_reference_white_nits());
    }
    if (source_transfer == 4u) {
        // HLG: inverse OETF to scene linear, then the BT.2100 OOTF (system
        // gamma 1.2 at the 1000 nit nominal peak) to display linear,
        // normalized to source reference white like the PQ branch above.
        const float hlg_nominal_peak_nits = 1000.0;
        const float hlg_system_gamma = 1.2;
        float3 scene = float3(
            hlg_inverse_oetf(rgb.r),
            hlg_inverse_oetf(rgb.g),
            hlg_inverse_oetf(rgb.b)
        );
        float scene_luma = max(dot(luma_coefficients.xyz, scene), 0.000001);
        return scene * (hlg_nominal_peak_nits * pow(scene_luma, hlg_system_gamma - 1.0)
            / source_reference_white_nits());
    }
    if (source_transfer == 1u) {
        return pow(rgb, float3(2.2, 2.2, 2.2));
    }
    if (source_transfer == 2u) {
        return pow(rgb, float3(2.4, 2.4, 2.4));
    }
    return rgb;
}

float3 source_reference_to_nits(float3 rgb) {
    return max(rgb, float3(0.0, 0.0, 0.0)) * source_reference_white_nits();
}

float pq_code(float nits) {
    return pq_inverse_eotf(clamp(nits, 0.0, 10000.0) / 10000.0);
}

float nits_from_pq(float code) {
    return 10000.0 * pq_eotf(clamp(code, 0.0, 1.0));
}

// libplacebo pl_smoothstep with arbitrary edge order (HLSL smoothstep has
// undefined results when edge0 >= edge1, and libplacebo's knee tuning term
// deliberately uses reversed edges).
float sstep(float edge0, float edge1, float x) {
    float t = clamp((x - edge0) / (edge1 - edge0), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

// Simple primaries conversion (HDR10 output path); the tone-mapped path
// converts primaries inside the IPT roundtrip instead.
float3 apply_gamut_map(float3 rgb) {
    return float3(
        dot(gamut_matrix_rows[0].xyz, rgb),
        dot(gamut_matrix_rows[1].xyz, rgb),
        dot(gamut_matrix_rows[2].xyz, rgb)
    );
}

// libplacebo st2094_pick_knee evaluated on absolute PQ codes. The source
// pivot follows the scene average luminance when known and stays within
// [10%, 80%] of the range; the destination pivot rescales it into the output
// range and then adapts towards the 1:1 line (knee_adaptation 0.4).
float2 st2094_pick_knee(float src_min, float src_max, float src_avg, float dst_min, float dst_max) {
    const float knee_adaptation = 0.4;
    const float min_knee = 0.1;
    const float max_knee = 0.8;
    const float def_knee = 0.4;
    float src_knee_min = lerp(src_min, src_max, min_knee);
    float src_knee_max = lerp(src_min, src_max, max_knee);
    float dst_knee_min = lerp(dst_min, dst_max, min_knee);
    float dst_knee_max = lerp(dst_min, dst_max, max_knee);
    float fallback = lerp(src_min, src_max, def_knee);
    float src_knee = clamp(src_avg > 0.0 ? src_avg : fallback, src_knee_min, src_knee_max);
    float target = (src_knee - src_min) / max(src_max - src_min, 0.000001);
    float adapted = lerp(dst_min, dst_max, target);
    float tuning = 1.0 - sstep(max_knee, def_knee, target) * sstep(min_knee, def_knee, target);
    float adaptation = lerp(knee_adaptation, 1.0, tuning);
    float dst_knee = clamp(lerp(src_knee, adapted, adaptation), dst_knee_min, dst_knee_max);
    return float2(src_knee, dst_knee);
}

// The tone-map curve evaluated on the IPT intensity axis (PQ codes),
// mirroring libplacebo's tone-map functions. `param` is the per-operator
// curve parameter from ToneMapConfig::curve_param (0 = operator default).
float tone_map_curve_pq(float x_in, float param) {
    float src_peak = source_peak_nits();
    float dst_peak = target_peak_nits();
    float src_avg = tone_map_extra.y;
    float dst_black = tone_map_extra.z;
    float in_min = 0.0;
    float in_max = max(pq_code(src_peak), 0.000001);
    float out_min = pq_code(dst_black);
    float out_max = max(pq_code(dst_peak), 0.000001);
    float out_range = max(out_max - out_min, 0.000001);
    float x = clamp(x_in, in_min, in_max);
    if (tone_map == 0u) {
        // Clip: values within the source range pass through untouched.
        return x;
    }
    if (tone_map == 1u) {
        // Reinhard (output-relative, libplacebo pl_tone_map_reinhard).
        //
        // libplacebo evaluates this curve in the linear PL_HDR_NORM domain
        // and only the PQ-domain operators (BT.2390, spline, ST 2094-10)
        // work on encoded values. Running it on PQ codes bends the curve's
        // meaning: against a 1000->203 nit target mid-tones darken badly, and
        // the Mobius knee lands far below its intended position. Rescale to
        // linear nits here and encode back at the end.
        float in_max_nits = max(src_peak, 0.000001);
        float out_min_nits = dst_black;
        float out_range_nits = max(dst_peak - dst_black, 0.000001);
        float peak = in_max_nits / out_range_nits;
        float contrast = param > 0.0 ? param : 0.5;
        float offset = (1.0 - contrast) / max(contrast, 0.000001);
        float scale = (peak + offset) / peak;
        float t = clamp(nits_from_pq(x), 0.0, in_max_nits) / out_range_nits;
        float mapped = t / (t + offset) * scale;
        return pq_code(mapped * out_range_nits + out_min_nits);
    }
    if (tone_map == 2u) {
        // Mobius: Mobius transform with a 1:1 linear region below the knee,
        // also evaluated in linear nits (see the Reinhard note above). The
        // knee j is relative to the output range, so the linear region ends
        // at dst_black + j * (dst_peak - dst_black).
        float in_max_nits = max(src_peak, 0.000001);
        float out_min_nits = dst_black;
        float out_range_nits = max(dst_peak - dst_black, 0.000001);
        float peak = in_max_nits / out_range_nits;
        float j = param > 0.0 ? param : 0.3;
        float a = -j * j * (peak - 1.0) / (j * j - 2.0 * j + peak);
        float b = (j * j - 2.0 * j * peak + peak) / max(peak - 1.0, 0.000001);
        float scale = (b * b + 2.0 * b * j + j * j) / (b - a);
        float t = clamp(nits_from_pq(x), 0.0, in_max_nits) / out_range_nits;
        float mapped = t > j ? scale * (t + a) / (t + b) : t;
        return pq_code(mapped * out_range_nits + out_min_nits);
    }
    if (tone_map == 3u) {
        // ITU-R BT.2390 EETF with black-point compensation (the libplacebo
        // version also compensates target black; the earlier port skipped it).
        float knee_offset = param > 0.0 ? param : 1.0;
        float max_lum = clamp(out_max / in_max, 0.0, 1.0);
        float min_lum = out_min / in_max;
        float ks = (1.0 + knee_offset) * max_lum - knee_offset;
        float bp = min(max(1.0 / max(min_lum, 0.000001), 0.0), 4.0);
        float u = x / in_max;
        if (ks < 1.0 && u > ks) {
            float tb = (u - ks) / (1.0 - ks);
            float tb2 = tb * tb;
            float tb3 = tb2 * tb;
            u = (2.0 * tb3 - 3.0 * tb2 + 1.0) * ks
              + (tb3 - 2.0 * tb2 + tb) * (1.0 - ks)
              + (-2.0 * tb3 + 3.0 * tb2) * max_lum;
        }
        if (u < 1.0) {
            u = u + min_lum * pow(1.0 - u, bp);
            float gain = max_lum < 1.0
                ? 1.0 / (1.0 + min_lum / max_lum * pow(1.0 - max_lum, bp))
                : 1.0;
            u = gain * (u - min_lum) + min_lum;
        }
        return u * in_max;
    }
    if (tone_map == 4u) {
        // Spline: perceptually linear single-pivot polynomial, the default
        // tone map of libplacebo and mpv's gpu-next renderer.
        float contrast = param > 0.0 ? param : 0.3;
        float fallback_avg = clamp(0.4 * src_peak, 100.0, 400.0);
        float effective_src_avg = src_avg > 0.0 ? src_avg : fallback_avg;
        float2 knee = st2094_pick_knee(
            in_min,
            in_max,
            pq_code(effective_src_avg),
            out_min,
            out_max
        );
        float src_pivot = knee.x;
        float dst_pivot = knee.y;
        float slope0 = (dst_pivot - out_min) / max(src_pivot - in_min, 0.000001);
        float ratio = clamp(1.5 * (in_max / out_max - 1.0), 0.2, 1.2);
        float slope = pow(slope0, (1.0 - contrast) * ratio);
        float in_min0 = in_min - src_pivot;
        float in_max0 = in_max - src_pivot;
        float out_min0 = out_min - dst_pivot;
        float out_max0 = out_max - dst_pivot;
        float pa = (out_min0 - slope * in_min0) / (in_min0 * in_min0);
        float qa = (slope * in_max0 - out_max0) / (2.0 * in_max0 * in_max0 * in_max0);
        float qb = -3.0 * (slope * in_max0 - out_max0) / (2.0 * in_max0 * in_max0);
        float xr = x - src_pivot;
        float mapped = xr > 0.0
            ? ((qa * xr + qb) * xr + slope) * xr
            : (pa * xr + slope) * xr;
        return mapped + dst_pivot;
    }
    if (tone_map == 5u) {
        // ITU-R BT.2446 method A: Weber-law log compression from the source
        // peak envelope and a standardized S-curve (mpv's recommended curve
        // for well-mastered content).
        float phdr = 1.0 + 32.0 * pow(src_peak / 10000.0, 1.0 / 2.4);
        float psdr = 1.0 + 32.0 * pow(dst_peak / 10000.0, 1.0 / 2.4);
        float t = pow(nits_from_pq(x) / max(src_peak, 0.000001), 1.0 / 2.4);
        t = log(1.0 + (phdr - 1.0) * t) / log(phdr);
        if (t <= 0.7399) {
            t = 1.0770 * t;
        } else if (t < 0.9909) {
            t = (-1.1510 * t + 2.7811) * t - 0.6302;
        } else {
            t = 0.5 * t + 0.5;
        }
        t = (pow(psdr, t) - 1.0) / (psdr - 1.0);
        // BT.1886 EOTF from the target black point and peak.
        float lb = pow(max(dst_black, 0.0), 1.0 / 2.4);
        float lw = pow(max(dst_peak, 0.0), 1.0 / 2.4);
        return pq_code(pow((lw - lb) * t + lb, 2.4));
    }
    // SMPTE ST 2094-10 (DolbyVision's dynamic-metadata curve): rational
    // Mobius interpolation in absolute nits; coefficients are solved per
    // frame on the CPU from the same scene pivot.
    float c1 = tone_map_coeffs.x;
    float c2 = tone_map_coeffs.y;
    float c3 = tone_map_coeffs.z;
    float x_nits = nits_from_pq(x);
    float y_nits = (c1 + c2 * x_nits) / max(1.0 + c3 * x_nits, 0.000001);
    return pq_code(clamp(y_nits, 0.0, 10000.0));
}

float3 tone_map_nits(float3 input_nits) {
    if (target_transfer == 3u) {
        // HDR10 output: convert primaries by the gamut matrix and clamp to
        // the PQ range (no tone mapping; the display does the HDR mapping).
        return clamp(apply_gamut_map(max(input_nits, float3(0.0, 0.0, 0.0)) / source_reference_white_nits())
            * source_reference_white_nits(), float3(0.0, 0.0, 0.0), float3(10000.0, 10000.0, 10000.0));
    }
    // Clip alone does not imply identity. The IPT pass also converts
    // primaries (packed as source << 8 | target) and can apply a gamut LUT.
    if (tone_map == 0u && source_transfer < 3u && gamut_lut_enabled == 0u
        && (gamut_primaries >> 8u) == (gamut_primaries & 255u)) {
        return clamp(input_nits, float3(0.0, 0.0, 0.0), float3(10000.0, 10000.0, 10000.0));
    }
    // libplacebo color map: RGB in source primaries (absolute nits) to
    // HPE-LMS, PQ-encode, IPT, map the intensity axis and apply the
    // hue-preserving chroma rule, then decode back to RGB in the target
    // primaries. The primaries conversion happens inside this roundtrip.
    float3 rgb = max(input_nits, float3(0.0, 0.0, 0.0));
    float3 lms = float3(
        dot(ipt_matrix_rows[0].xyz, rgb),
        dot(ipt_matrix_rows[1].xyz, rgb),
        dot(ipt_matrix_rows[2].xyz, rgb)
    );
    float3 lmspq = float3(pq_code(lms.r), pq_code(lms.g), pq_code(lms.b));
    float3 ipt = float3(
        dot(float3(0.4, 0.4, 0.2), lmspq),
        dot(float3(4.455, -4.851, 0.396), lmspq),
        dot(float3(0.8056, 0.3572, -1.1628), lmspq)
    );
    float i_orig = ipt.x;
    ipt.x = tone_map_curve_pq(ipt.x, tone_map_extra.x);
    // Libplacebo's chroma rule: clamp the saturation boost when brightening
    // and desaturate (by the cubic hull term) when the mapping darkens.
    float2 hull = float2(i_orig, ipt.x);
    float2 hull_c = ((hull - float2(6.0, 6.0)) * hull + float2(9.0, 9.0)) * hull;
    float ratio = min(i_orig / max(ipt.x, 0.000001), hull_c.y / max(hull_c.x, 0.000001));
    ipt.yz = ipt.yz * ratio;
    if (gamut_lut_enabled != 0u) {
        // I axis spans the target's [black, peak] in PQ codes, matching
        // libplacebo's gamut.min_luma/max_luma (tone_map_extra.z is the
        // target black in nits, the same value the LUT was generated for).
        float lut_min = pq_code(tone_map_extra.z);
        float lut_max = max(pq_code(target_peak_nits()), 0.000001);
        float lut_range = max(lut_max - lut_min, 0.000001);
        float3 pos = float3(
            clamp((ipt.x - lut_min) / lut_range, 0.0, 1.0),
            clamp(2.0 * length(ipt.yz), 0.0, 1.0),
            0.5 + 0.5 * atan2(ipt.z, ipt.y) / 3.14159265
        );
        // libplacebo's texel_scale: the lattice position must be remapped to
        // the texel-center coordinate, otherwise the low end of the chroma
        // axis (whose first texel stores zero chroma) leaks in and crushes
        // saturation.
        float3 idx = float3(
            pos.x * (47.0 / 48.0) + 0.5 / 48.0,
            pos.y * (31.0 / 32.0) + 0.5 / 32.0,
            pos.z * (255.0 / 256.0) + 0.5 / 256.0
        );
        float3 sampled = gamutLut.Sample(videoSampler, idx).xyz;
        ipt = float3(sampled.x, sampled.y - 0.5, sampled.z - 0.5);
    }
    float3 lmspq_out = float3(
        dot(float3(1.0, 0.0975689, 0.205226), ipt),
        dot(float3(1.0, -0.113876, 0.133217), ipt),
        dot(float3(1.0, 0.0326151, -0.676887), ipt)
    );
    float3 lms_out = float3(
        nits_from_pq(lmspq_out.r),
        nits_from_pq(lmspq_out.g),
        nits_from_pq(lmspq_out.b)
    );
    return float3(
        dot(ipt_matrix_rows[6].xyz, lms_out),
        dot(ipt_matrix_rows[7].xyz, lms_out),
        dot(ipt_matrix_rows[8].xyz, lms_out)
    );
}

// Hue-preserving gamut mapping: the linear gamut matrix can push highly
// saturated wide-gamut colors outside the target gamut (negative
// components). Blending those towards luma shifts hue - BT.2020 primary
// red picks up blue and turns pink. Instead blend towards the naive clip
// by an out-of-gamut smoothstep factor: slightly-out colors stay nearly
// intact, strongly-out primaries land on the pure target primary with
// their hue intact, matching mpv's perceptual gamut handling. Mirrors the
// WGSL/MSL gamut_compress and the Rust reference in pipeline.rs tests.
// Brightness overshoot (> 1) is left for the tone map.
float3 gamut_compress(float3 rgb) {
    float lo = min(rgb.r, min(rgb.g, rgb.b));
    float outness = max(-lo, 0.0);
    float k = smoothstep(0.0, 1.0, outness);
    return lerp(rgb, clamp(rgb, 0.0, 1.0), k);
}

float3 target_nits_to_reference_linear(float3 input_nits) {
    // libplacebo's encode maps [target black, target peak] onto [0, 1] where
    // 1.0 is the target reference white, so the tone-map black-point
    // compensation lands back on true black instead of lifting it.
    float black = tone_map_extra.z;
    float peak = target_peak_nits();
    float range = max(peak - black, 0.0001);
    return max(input_nits - float3(black, black, black), float3(0.0, 0.0, 0.0)) / range
        * (range / target_reference_white_nits());
}

float3 target_reference_linear_to_output(float3 rgb) {
    if (scene_linear != 0u) {
        return max(rgb, float3(0.0, 0.0, 0.0));
    }
    if (target_transfer == 3u) {
        const float pq_absolute_peak_nits = 10000.0;
        float3 out_nits = max(rgb, float3(0.0, 0.0, 0.0)) * target_reference_white_nits();
        return float3(
            pq_inverse_eotf(out_nits.r / pq_absolute_peak_nits),
            pq_inverse_eotf(out_nits.g / pq_absolute_peak_nits),
            pq_inverse_eotf(out_nits.b / pq_absolute_peak_nits)
        );
    }
    if (edr_output != 0u) {
        return max(rgb, float3(0.0, 0.0, 0.0));
    }
    if (target_transfer == 1u) {
        return pow(max(rgb, float3(0.0, 0.0, 0.0)), float3(1.0 / 2.2, 1.0 / 2.2, 1.0 / 2.2));
    }
    if (target_transfer == 2u) {
        return pow(max(rgb, float3(0.0, 0.0, 0.0)), float3(1.0 / 2.4, 1.0 / 2.4, 1.0 / 2.4));
    }
    return rgb;
}

float4 final_output(float3 rgb, float alpha) {
    float3 output_rgb;
    if (scene_linear != 0u) {
        output_rgb = max(rgb, float3(0.0, 0.0, 0.0)) * alpha;
        return float4(output_rgb, alpha);
    }
    if (target_transfer == 3u) {
        output_rgb = clamp(rgb, float3(0.0, 0.0, 0.0), float3(1.0, 1.0, 1.0)) * alpha;
        return float4(output_rgb, alpha);
    }
    if (edr_output != 0u) {
        float headroom = max(target_peak_nits() / target_reference_white_nits(), 1.0);
        output_rgb = clamp(rgb, float3(0.0, 0.0, 0.0), float3(headroom, headroom, headroom)) * alpha;
        return float4(output_rgb, alpha);
    }
    output_rgb = clamp(rgb, float3(0.0, 0.0, 0.0), float3(1.0, 1.0, 1.0)) * alpha;
    return float4(output_rgb, alpha);
}

void expand_ycbcr_range(float y_in, float2 cbcr_in, out float y, out float2 cbcr) {
    if (is_p010 != 0u) {
        // P010 stores 10-bit codes as code << 6 in a 16-bit UNORM texture.
        const float p010_scale = 65535.0 / 65472.0;
        y_in *= p010_scale;
        cbcr_in *= p010_scale;
    }
    if (full_range != 0u) {
        y = y_in;
        cbcr = cbcr_in - float2(0.5, 0.5);
        return;
    }
    if (is_p010 != 0u) {
        y = (y_in - (64.0 / 1023.0)) * (1023.0 / 876.0);
        cbcr = (cbcr_in - float2(512.0 / 1023.0, 512.0 / 1023.0)) * (1023.0 / 896.0);
        return;
    }
    y = (y_in - (16.0 / 255.0)) * (255.0 / 219.0);
    cbcr = (cbcr_in - float2(128.0 / 255.0, 128.0 / 255.0)) * (255.0 / 224.0);
}

// Dolby Vision RPU reshaping, ported from libplacebo's `pl_shader_dovi_reshape`
// (the renderer behind mpv's Dolby Vision mapping). The base-layer signal is
// reshaped per component through piecewise polynomial/MMR curves selected by
// pivot comparison, where MMR coefficients mix all three raw components.
float3 dovi_reshaped_signal(float3 sig_in) {
    float3 sig = clamp(sig_in, 0.0, 1.0);
    float result[3] = { sig.r, sig.g, sig.b };
    float4 flags = dovi.dovi_flags;
    for (uint c = 0; c < 3u; c++) {
        uint segments = uint(flags[1u + c]);
        if (segments == 0u) {
            continue;
        }
        float s = result[c];
        uint index = 0u;
        for (uint i = 0u; i < 7u; i++) {
            float4 pivot_row = dovi.dovi_pivots[2u * c + i / 4u];
            float pivot = pivot_row[i % 4u];
            if (s >= pivot) {
                index = index + 1u;
            }
        }
        float4 coeff = dovi.dovi_coefficients[8u * c + index];
        if (coeff.w < 0.5) {
            s = (coeff.z * s + coeff.y) * s + coeff.x;
        } else {
            uint base = 48u * c + uint(coeff.y);
            uint order = uint(coeff.w);
            float4 sig_x = float4(
                sig.x * sig.y,
                sig.x * sig.z,
                sig.y * sig.z,
                sig.x * sig.y * sig.z
            );
            s = coeff.x;
            s = s + dot(dovi.dovi_mmr[base].xyz, sig);
            s = s + dot(dovi.dovi_mmr[base + 1u], sig_x);
            if (order >= 2u) {
                float3 sig2 = sig * sig;
                float4 sig_x2 = sig_x * sig_x;
                s = s + dot(dovi.dovi_mmr[base + 2u].xyz, sig2);
                s = s + dot(dovi.dovi_mmr[base + 3u], sig_x2);
                if (order >= 3u) {
                    s = s + dot(dovi.dovi_mmr[base + 4u].xyz, sig2 * sig);
                    s = s + dot(dovi.dovi_mmr[base + 5u], sig_x2 * sig_x);
                }
            }
        }
        float4 bounds = dovi.dovi_bounds[c];
        result[c] = clamp(s, bounds.x, bounds.y);
    }
    return float3(result[0], result[1], result[2]);
}

// Reshaped nonlinear signal to PQ-encoded IPT via the RPU's ycc_to_rgb matrix
// and signal offsets. Applying the RPU offsets keeps integer offset codes
// exactly on sample codes (2^bits/(2^bits-1) folded in on the CPU).
float3 dovi_signal_to_pq_rgb(float3 sig) {
    float3 reshaped = dovi_reshaped_signal(sig) - dovi.dovi_nonlinear_offset.xyz;
    return float3(
        dot(dovi.dovi_nonlinear_matrix[0].xyz, reshaped),
        dot(dovi.dovi_nonlinear_matrix[1].xyz, reshaped),
        dot(dovi.dovi_nonlinear_matrix[2].xyz, reshaped)
    );
}

// Linearized BT.2020-referred HPE LMS back to linear RGB, using the composite
// of the fixed HPE inverse with the RPU's rgb_to_lms matrix (premultiplied on
// the CPU, matching libplacebo's dovi_lms2rgb).
float3 dovi_lms_to_rgb(float3 lin) {
    return float3(
        dot(dovi.dovi_lms_matrix[0].xyz, lin),
        dot(dovi.dovi_lms_matrix[1].xyz, lin),
        dot(dovi.dovi_lms_matrix[2].xyz, lin)
    );
}

VsOut vs_main(VsIn input) {
    VsOut output;
    output.position = float4(input.position, 0.0, 1.0);
    output.texcoord = input.texcoord;
    return output;
}

float packed_luma_texel(int2 virtual_coord_in, int2 virtual_size) {
    int2 virtual_coord = clamp(virtual_coord_in, int2(0, 0), virtual_size - int2(1, 1));
    int2 packed_coord = virtual_coord >> int2(1, 1);
    float4 packed = lumaTex.Load(int3(packed_coord, 0));
    uint component = uint((virtual_coord.y & 1) * 2 + (virtual_coord.x & 1));
    if (component == 0) {
        return packed.r;
    }
    if (component == 1) {
        return packed.g;
    }
    if (component == 2) {
        return packed.b;
    }
    return packed.a;
}

// Reconstruct bilinear sampling of the virtual 2W x 2H luma texture stored
// as packed TL/TR/BL/BR RGBA texels by the D3D11 ArtCNN compute pass.
float sample_packed_luma(float2 texcoord) {
    uint packed_width;
    uint packed_height;
    lumaTex.GetDimensions(packed_width, packed_height);
    int2 virtual_size = int2(packed_width, packed_height) * int2(2, 2);
    float2 sample_position = saturate(texcoord) * float2(virtual_size) - float2(0.5, 0.5);
    int2 lo = int2(floor(sample_position));
    float2 fraction = frac(sample_position);
    float y0 = lerp(
        packed_luma_texel(lo, virtual_size),
        packed_luma_texel(lo + int2(1, 0), virtual_size),
        fraction.x
    );
    float y1 = lerp(
        packed_luma_texel(lo + int2(0, 1), virtual_size),
        packed_luma_texel(lo + int2(1, 1), virtual_size),
        fraction.x
    );
    return lerp(y0, y1, fraction.y);
}

float4 ps_main(VsOut input) : SV_Target {
    uint base_input_mode = input_mode & 255u;
    bool packed_alpha = (input_mode & 256u) != 0u;
    float2 color_coord = packed_alpha
        ? float2(input.texcoord.x * 0.5, input.texcoord.y)
        : input.texcoord;
    float2 alpha_coord = float2(0.5 + input.texcoord.x * 0.5, input.texcoord.y);
    float2 luma_coord = color_coord * texture_scales.xy;
    float2 chroma_coord = color_coord * texture_scales.zw;
    alpha_coord *= texture_scales.xy;
    if (packed_alpha) {
        // Only the visible part of a padded decode texture is split in half.
        uint y_width, y_height, uv_width, uv_height;
        lumaTex.GetDimensions(y_width, y_height);
        chromaTex.GetDimensions(uv_width, uv_height);
        float y_half_texel = 0.5 / float(y_width);
        float uv_half_texel = 0.5 / float(uv_width);
        luma_coord.x = min(luma_coord.x, texture_scales.x * 0.5 - y_half_texel);
        chroma_coord.x = min(chroma_coord.x, texture_scales.z * 0.5 - uv_half_texel);
        alpha_coord.x = clamp(alpha_coord.x, texture_scales.x * 0.5 + y_half_texel,
                              texture_scales.x - y_half_texel);
    }
    float y_sample = base_input_mode == 2u
        ? sample_packed_luma(luma_coord)
        : lumaTex.Sample(videoSampler, luma_coord).r;
    float2 cbcr_sample = chromaTex.Sample(videoSampler, chroma_coord).rg;
    bool dovi_enabled = dovi.dovi_flags.x != 0.0;
    bool dovi_ycbcr_input = dovi_enabled && (base_input_mode == 0u || base_input_mode == 2u);
    float3 rgb;
    if (dovi_ycbcr_input) {
        // The base layer carries the raw 12-bit DV signal (10-bit container,
        // full range); range expansion and the YCbCr matrix are replaced by
        // the RPU reshaping + ycc_to_rgb path.
        float3 sig = float3(y_sample, cbcr_sample.x, cbcr_sample.y);
        if (is_p010 != 0u) {
            sig *= 65535.0 / 65472.0;
        }
        rgb = dovi_signal_to_pq_rgb(sig);
    } else {
        float y;
        float2 cbcr;
        expand_ycbcr_range(y_sample, cbcr_sample, y, cbcr);

        float kr = luma_coefficients.x;
        float kg = max(luma_coefficients.y, 0.000001);
        float kb = luma_coefficients.z;
        rgb.r = y + 2.0 * (1.0 - kr) * cbcr.y;
        rgb.b = y + 2.0 * (1.0 - kb) * cbcr.x;
        rgb.g = (y - kr * rgb.r - kb * rgb.b) / kg;
    }
    rgb = transfer_to_source_reference_linear(rgb);
    if (dovi_ycbcr_input) {
        rgb = dovi_lms_to_rgb(rgb);
    }
    rgb = source_reference_to_nits(rgb);
    rgb = tone_map_nits(rgb);
    rgb = target_nits_to_reference_linear(rgb);
    rgb = gamut_compress(rgb);
    rgb = target_reference_linear_to_output(rgb);
    float alpha = 1.0;
    if (packed_alpha) {
        float alpha_sample = lumaTex.Sample(
            videoSampler,
            alpha_coord
        ).r;
        float unused_y;
        float2 unused_cbcr;
        expand_ycbcr_range(alpha_sample, float2(0.5, 0.5), unused_y, unused_cbcr);
        alpha = saturate(unused_y);
    }
    return final_output(rgb, alpha);
}

float4 encode_ps_main(VsOut input) : SV_Target {
    float3 rgb = lumaTex.Sample(videoSampler, input.texcoord).rgb;
    rgb = target_reference_linear_to_output(rgb);
    return final_output(rgb, 1.0);
}
"#;

const OVERLAY_SHADER_SOURCE: &[u8] = br#"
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
"#;

#[repr(C)]
#[derive(Clone, Copy)]
struct VideoVertex {
    position: [f32; 2],
    texcoord: [f32; 2],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct D3d11VideoConstants {
    common: VideoUniforms,
    texture_scales: [f32; 4],
}

/// Overlay quad uniforms, byte-compatible with the HLSL `OverlayConstants`
/// cbuffer (80 bytes, 16-byte aligned). `ui_nits.x` is SDR UI white and
/// `ui_nits.y` is the target reference white when compositing scene-linear.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
struct OverlayUniforms {
    rect: [f32; 4],
    tex_rect: [f32; 4],
    viewport: [f32; 2],
    overlay_mode: u32,
    reserved0: u32,
    color: [f32; 4],
    ui_nits: [f32; 4],
}

impl OverlayUniforms {
    #[allow(clippy::too_many_arguments)]
    fn rgba_plane(
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        viewport_w: u32,
        viewport_h: u32,
        target: TargetColorState,
    ) -> Self {
        Self {
            rect: [x as f32, y as f32, width as f32, height as f32],
            tex_rect: [0.0, 0.0, 1.0, 1.0],
            viewport: [viewport_w.max(1) as f32, viewport_h.max(1) as f32],
            overlay_mode: 0,
            reserved0: 0,
            color: [1.0, 1.0, 1.0, 1.0],
            ui_nits: overlay_ui_nits(target),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn alpha_atlas(
        color_rgba: u32,
        place_x: i32,
        place_y: i32,
        place_w: u32,
        place_h: u32,
        atlas_x: u32,
        atlas_w: u32,
        atlas_h: u32,
        viewport_w: u32,
        viewport_h: u32,
        target: TargetColorState,
    ) -> Self {
        let color = AssColor::from_libass_rgba(color_rgba);
        let aw = atlas_w.max(1) as f32;
        let ah = atlas_h.max(1) as f32;
        Self {
            rect: [
                place_x as f32,
                place_y as f32,
                place_w as f32,
                place_h as f32,
            ],
            tex_rect: [
                atlas_x as f32 / aw,
                0.0,
                place_w as f32 / aw,
                place_h as f32 / ah,
            ],
            viewport: [viewport_w.max(1) as f32, viewport_h.max(1) as f32],
            overlay_mode: 1,
            reserved0: 0,
            color: [
                f32::from(color.red) / 255.0,
                f32::from(color.green) / 255.0,
                f32::from(color.blue) / 255.0,
                f32::from(color.alpha) / 255.0,
            ],
            ui_nits: overlay_ui_nits(target),
        }
    }
}

impl OverlayUniforms {
    /// An emoji from the premultiplied picture atlas, at `opacity`.
    fn picture_rect(
        opacity: f32,
        rect: [f32; 4],
        tex_rect: [f32; 4],
        viewport_w: u32,
        viewport_h: u32,
        target: TargetColorState,
    ) -> Self {
        Self {
            rect,
            tex_rect,
            viewport: [viewport_w.max(1) as f32, viewport_h.max(1) as f32],
            overlay_mode: 2,
            reserved0: 0,
            color: [1.0, 1.0, 1.0, opacity],
            ui_nits: overlay_ui_nits(target),
        }
    }
}

fn overlay_ui_nits(target: TargetColorState) -> [f32; 4] {
    if matches!(target.transfer, TransferFunction::Pq) {
        let reference_white = target.reference_white_nits.max(1.0);
        [reference_white, reference_white, 0.0, 0.0]
    } else {
        [100.0, 0.0, 0.0, 0.0]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct D3d11RendererStats {
    pub surface_width: u32,
    pub surface_height: u32,
    pub rendered_frames: u64,
    pub software_video_frames: u64,
    pub hardware_video_frames: u64,
    pub zero_copy_video_frames: u64,
    pub direct_zero_copy_video_frames: u64,
    pub shared_handle_video_frames: u64,
    pub cpu_video_frame_fallbacks: u64,
    pub hdr_source_frames: u64,
    pub hdr10_output_frames: u64,
    pub sdr_tonemap_frames: u64,
    pub tonemap_passes: u64,
    pub tonemap_cache_hits: u64,
    pub hdr10_metadata_updates: u64,
    pub hdr10_metadata_failures: u64,
    pub hdr10_output_failures: u64,
    pub hdr10_output_active: bool,
    pub import_failures: u64,
    pub prepared_overlay_frames: u64,
    pub prepared_overlay_subtitle_planes: u64,
    pub overlay_alpha_atlas_uploads: u64,
    pub overlay_alpha_atlas_reuses: u64,
    pub danmaku_passes: u64,
    pub danmaku_items: u64,
    pub attached: bool,
}

struct D3d11DeviceState {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    vertex_shader: ID3D11VertexShader,
    pixel_shader: ID3D11PixelShader,
    encode_pixel_shader: ID3D11PixelShader,
    input_layout: ID3D11InputLayout,
    vertex_buffer: ID3D11Buffer,
    constants: ID3D11Buffer,
    sampler: ID3D11SamplerState,
    overlay_vertex_shader: ID3D11VertexShader,
    overlay_pixel_shader: ID3D11PixelShader,
    overlay_constants: ID3D11Buffer,
    overlay_sampler: ID3D11SamplerState,
    overlay_blend: ID3D11BlendState,
    danmaku_pipeline: D3d11DanmakuPipeline,
    // The outer option tracks whether this device has been queried.
    p010_upload_shader: Option<Option<ID3D11ComputeShader>>,
    p010_chroma_staging: Option<p010_upload::ChromaStaging>,
}

struct AttachedSurface {
    hwnd: HWND,
    composition: bool,
    flutter_texture: bool,
    metrics: SurfaceMetrics,
    output_mode: D3d11OutputMode,
    swapchain: Option<IDXGISwapChain1>,
    output_texture: Option<ID3D11Texture2D>,
    // Immutable, GPU-complete snapshot exported to Flutter. Never render into
    // this resource again: opening its handle is not GPU consumer completion.
    published_texture: Option<ID3D11Texture2D>,
    render_target: Option<ID3D11RenderTargetView>,
    linear_texture: Option<ID3D11Texture2D>,
    linear_render_target: Option<ID3D11RenderTargetView>,
    linear_shader_resource: Option<ID3D11ShaderResourceView>,
    // Ping-pong GPU snapshots for alpha-blended composition surfaces while the
    // host visual is translucent (`0 < Opacity < 1`). Dropped at full opacity.
    blended_textures: [Option<ID3D11Texture2D>; 2],
    blended_slot: usize,
    blended_generation: u64,
    blended_has_frame: bool,
}

impl AttachedSurface {
    fn targets_ready(&self) -> bool {
        (if self.flutter_texture {
            self.output_texture.is_some()
        } else {
            self.swapchain.is_some()
        }) && self.render_target.is_some()
            && (!matches!(self.output_mode, D3d11OutputMode::Hdr10)
                || (self.linear_render_target.is_some() && self.linear_shader_resource.is_some()))
    }
}

struct ImportedVideoFrame {
    _frame: Option<Frame>,
    _texture: ID3D11Texture2D,
    _chroma_texture: Option<ID3D11Texture2D>,
    luma: ID3D11ShaderResourceView,
    chroma: ID3D11ShaderResourceView,
    width: u32,
    height: u32,
    tex_rect: D3d11TexRect,
    _array_index: u32,
    frame_token: u64,
    constants: VideoUniforms,
    source_color: SourceColorState,
}

struct PresentedAlphaPlacement {
    x: i32,
    y: i32,
    color: u32,
}

struct PresentedOverlay {
    viewport: crate::overlay::OverlayViewport,
    subtitle_planes: Vec<crate::subtitle::SubtitleBitmapPlane>,
    placements: Box<[PresentedAlphaPlacement]>,
    alpha: std::sync::Arc<alpha_atlas::AlphaSnapshot>,
}

impl PresentedOverlay {
    fn new(
        frame: &OverlayFrame,
        alpha: Option<&std::sync::Arc<alpha_atlas::AlphaSnapshot>>,
    ) -> Self {
        Self {
            viewport: frame.viewport,
            subtitle_planes: frame.subtitle_planes.clone(),
            placements: frame
                .subtitle_alpha_planes
                .iter()
                .map(|b| PresentedAlphaPlacement {
                    x: b.placement.x,
                    y: b.placement.y,
                    color: b.color_rgba,
                })
                .collect(),
            alpha: alpha
                .cloned()
                .unwrap_or_else(|| alpha_atlas::AlphaSnapshot::new(&frame.subtitle_alpha_planes)),
        }
    }

    fn update(
        &mut self,
        frame: &OverlayFrame,
        alpha: Option<&std::sync::Arc<alpha_atlas::AlphaSnapshot>>,
    ) {
        self.viewport = frame.viewport;
        if self.subtitle_planes != frame.subtitle_planes {
            self.subtitle_planes = frame.subtitle_planes.clone();
        }
        if self.placements.len() != frame.subtitle_alpha_planes.len()
            || !self
                .placements
                .iter()
                .zip(&frame.subtitle_alpha_planes)
                .all(|(a, b)| {
                    a.x == b.placement.x && a.y == b.placement.y && a.color == b.color_rgba
                })
        {
            self.placements = frame
                .subtitle_alpha_planes
                .iter()
                .map(|b| PresentedAlphaPlacement {
                    x: b.placement.x,
                    y: b.placement.y,
                    color: b.color_rgba,
                })
                .collect();
        }
        if let Some(alpha) = alpha {
            self.alpha = alpha.clone();
        } else if !self.alpha.matches(&frame.subtitle_alpha_planes) {
            self.alpha = alpha_atlas::AlphaSnapshot::new(&frame.subtitle_alpha_planes);
        }
    }

    fn matches(&self, frame: &OverlayFrame) -> bool {
        self.viewport == frame.viewport
            && self.subtitle_planes == frame.subtitle_planes
            && self.placements.len() == frame.subtitle_alpha_planes.len()
            && self
                .placements
                .iter()
                .zip(&frame.subtitle_alpha_planes)
                .all(|(a, b)| {
                    a.x == b.placement.x && a.y == b.placement.y && a.color == b.color_rgba
                })
            && self.alpha.matches(&frame.subtitle_alpha_planes)
    }
}

struct PresentedScene {
    frame_token: u64,
    generation: u64,
    upscaler: LumaUpscalerMode,
    post_process_generation: u64,
    overlay: Option<PresentedOverlay>,
    danmaku: Option<DanmakuRenderPlan>,
}

impl PresentedScene {
    fn new(
        frame_token: u64,
        upscaler: LumaUpscalerMode,
        post_process_generation: u64,
        context: RenderFrameContext<'_>,
        alpha: Option<&std::sync::Arc<alpha_atlas::AlphaSnapshot>>,
    ) -> Self {
        Self {
            frame_token,
            generation: context.generation,
            upscaler,
            post_process_generation,
            overlay: context
                .overlay
                .map(|frame| PresentedOverlay::new(frame, alpha)),
            danmaku: context.danmaku.cloned(),
        }
    }

    fn matches(
        &self,
        frame_token: u64,
        upscaler: LumaUpscalerMode,
        post_process_generation: u64,
        context: RenderFrameContext<'_>,
    ) -> bool {
        self.frame_token == frame_token
            && self.generation == context.generation
            && self.upscaler == upscaler
            && self.post_process_generation == post_process_generation
            && self.overlay_matches(context.overlay)
            && self.danmaku_matches(context.danmaku)
    }

    fn overlay_matches(&self, overlay: Option<&OverlayFrame>) -> bool {
        match (self.overlay.as_ref(), overlay) {
            (Some(a), Some(b)) => a.matches(b),
            (None, None) => true,
            _ => false,
        }
    }

    fn danmaku_matches(&self, danmaku: Option<&DanmakuRenderPlan>) -> bool {
        match (self.danmaku.as_ref(), danmaku) {
            (Some(a), Some(b)) => {
                a.viewport == b.viewport
                    && a.atlas == b.atlas
                    && a.items == b.items
                    && a.color_atlas == b.color_atlas
                    && a.color_glyphs == b.color_glyphs
            }
            (None, None) => true,
            _ => false,
        }
    }

    fn update(
        &mut self,
        frame_token: u64,
        upscaler: LumaUpscalerMode,
        post_process_generation: u64,
        context: RenderFrameContext<'_>,
        alpha: Option<&std::sync::Arc<alpha_atlas::AlphaSnapshot>>,
    ) {
        // A new video frame need not copy unchanged subtitle/HUD pixels or
        // danmaku instances. Retain each cached buffer until its own content
        // changes; keep exact comparisons rather than lossy fingerprints.
        match (self.overlay.as_mut(), context.overlay) {
            (Some(previous), Some(frame)) => previous.update(frame, alpha),
            (None, Some(frame)) => self.overlay = Some(PresentedOverlay::new(frame, alpha)),
            (_, None) => self.overlay = None,
        }
        if !self.danmaku_matches(context.danmaku) {
            self.danmaku = context.danmaku.cloned();
        }
        self.frame_token = frame_token;
        self.generation = context.generation;
        self.upscaler = upscaler;
        self.post_process_generation = post_process_generation;
    }
}

#[derive(Debug, Clone, Copy)]
struct D3d11DrawRect {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct D3d11TexRect {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

impl D3d11TexRect {
    const FULL: Self = Self {
        x: 0.0,
        y: 0.0,
        width: 1.0,
        height: 1.0,
    };

    fn visible_region(
        visible_width: u32,
        visible_height: u32,
        texture_width: u32,
        texture_height: u32,
    ) -> Self {
        let texture_width = texture_width.max(1);
        let texture_height = texture_height.max(1);
        Self {
            x: 0.0,
            y: 0.0,
            width: visible_width.max(1).min(texture_width) as f32 / texture_width as f32,
            height: visible_height.max(1).min(texture_height) as f32 / texture_height as f32,
        }
    }

    fn right(self) -> f32 {
        (self.x + self.width).min(1.0)
    }

    fn bottom(self) -> f32 {
        (self.y + self.height).min(1.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum D3d11OutputMode {
    #[default]
    Sdr,
    Hdr10,
}

impl D3d11OutputMode {
    fn swapchain_format(self) -> DXGI_FORMAT {
        match self {
            Self::Sdr => SDR_SWAPCHAIN_FORMAT,
            Self::Hdr10 => HDR10_SWAPCHAIN_FORMAT,
        }
    }

    fn color_space(self) -> DXGI_COLOR_SPACE_TYPE {
        match self {
            Self::Sdr => DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
            Self::Hdr10 => DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
        }
    }

    fn target_color(self) -> TargetColorState {
        match self {
            Self::Sdr => TargetColorState::sdr(ColorPrimaries::Bt709),
            Self::Hdr10 => TargetColorState::hdr10(ColorPrimaries::Bt2020),
        }
    }

    fn target_color_for_source(self, source: SourceColorState) -> TargetColorState {
        match self {
            Self::Sdr if source.is_hdr() => {
                TargetColorState::sdr_tone_map_target(ColorPrimaries::Bt709)
            }
            _ => self.target_color(),
        }
    }
}

#[derive(Clone)]
struct D3d11OverlayTexture {
    _texture: ID3D11Texture2D,
    view: ID3D11ShaderResourceView,
}

struct D3d11OverlayDraw {
    texture: D3d11OverlayTexture,
    constants: OverlayUniforms,
}

struct D3d11SubtitleAlphaPage {
    layout: alpha_atlas::Page,
    texture: D3d11OverlayTexture,
}

struct D3d11SubtitleAlphaCache {
    key: alpha_atlas::ContentKey,
    pages: Box<[D3d11SubtitleAlphaPage]>,
    scratch: Vec<u8>,
}

struct D3d11DanmakuAtlasCache {
    version: u64,
    width: u32,
    height: u32,
    stride: usize,
    fill: D3d11OverlayTexture,
    outline: D3d11OverlayTexture,
}

enum D3d11SoftwareScratch {
    Packed(PlanarFrame),
    Yuv420pChroma {
        width: u32,
        height: u32,
        bytes: Vec<u8>,
    },
    P010Chroma {
        width: u32,
        height: u32,
        bytes: Vec<u8>,
    },
}

impl D3d11SoftwareScratch {
    fn bytes(&self) -> u64 {
        match self {
            Self::Packed(frame) => frame.luma.capacity() as u64 + frame.chroma.capacity() as u64,
            Self::Yuv420pChroma { bytes, .. } | Self::P010Chroma { bytes, .. } => {
                bytes.capacity() as u64
            }
        }
    }
}

enum D3d11SoftwareLuma<'a> {
    Packed(&'a [u8]),
    Borrowed(D3d11BorrowedLuma<'a>),
}

/// A raw initial-data pointer, never a Rust slice over decoder row padding.
/// The frame remains borrowed until synchronous CreateTexture2D has returned.
struct D3d11BorrowedLuma<'a> {
    _frame: &'a Frame,
    data: *const u8,
    pitch: u32,
    width: u32,
    height: u32,
}

impl<'a> D3d11BorrowedLuma<'a> {
    fn new(
        frame: &'a Frame,
        (width, height): (usize, usize),
        data: *const u8,
        stride: usize,
        row_bytes: usize,
    ) -> std::result::Result<Option<Self>, ()> {
        if (width, height) != (frame.width() as usize, frame.height() as usize) {
            return Ok(None);
        }
        let pitch = u32::try_from(stride).map_err(|_| ())?;
        let visible_span = height
            .checked_sub(1)
            .and_then(|rows| rows.checked_mul(stride))
            .and_then(|prefix| prefix.checked_add(row_bytes))
            .ok_or(())?;
        let raw = frame.as_ptr();
        // Both callers check the visible layout first. The raw upload also
        // checks an addressable ref-backed pitch * height span. CPU packing
        // remains available when the backing covers only the visible rows.
        unsafe {
            if data != (*raw).data[0] {
                return Err(());
            }
            let buffer = erika_ffmpeg_sys::av_frame_get_plane_buffer(raw.cast_mut(), 0);
            if buffer.is_null() {
                return if (*raw).buf[0].is_null() && (*raw).nb_extended_buf == 0 {
                    Ok(None)
                } else {
                    Err(())
                };
            }
            let buffer = &*buffer;
            if buffer.data.is_null() {
                return Err(());
            }
            let offset = (data as usize)
                .checked_sub(buffer.data as usize)
                .ok_or(())?;
            if offset.checked_add(visible_span).ok_or(())? > buffer.size {
                return Err(());
            }
            let Some(span) = stride.checked_mul(height) else {
                return Ok(None);
            };
            if span > isize::MAX as usize
                || (data as usize).checked_add(span).is_none()
                || offset.checked_add(span).is_none_or(|end| end > buffer.size)
            {
                return Ok(None);
            }
        }
        Ok(Some(Self {
            _frame: frame,
            data,
            pitch,
            width: width as u32,
            height: height as u32,
        }))
    }

    fn create_texture(
        &self,
        state: &D3d11DeviceState,
        width: u32,
        height: u32,
        format: PlanarPixelFormat,
    ) -> Result<D3d11OverlayTexture> {
        if (width, height, format) != (self.width, self.height, PlanarPixelFormat::Nv12) {
            return Err(PlayerError::Renderer(
                "d3d11: borrowed luma layout mismatch".into(),
            ));
        }
        // SAFETY: dimensions and R8 format are tied to the checked frame view.
        // The frame borrow covers the synchronous call; padding is never a slice.
        unsafe {
            create_cpu_texture_from_ptr(
                state,
                self.width,
                self.height,
                DXGI_FORMAT_R8_UNORM,
                self.data,
                self.pitch,
            )
        }
    }
}

impl D3d11DanmakuAtlasCache {
    fn can_reuse_for(&self, atlas: &DanmakuGlyphAtlas) -> bool {
        self.version == atlas.version
            && self.width == atlas.width
            && self.height == atlas.height
            && self.stride == atlas.stride
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct DisplayHdrProbeState {
    probed_at: Instant,
    hdr_active: bool,
    monitor_known: bool,
    color_space: i32,
    bits_per_color: u32,
    max_luminance: f32,
    max_full_frame_luminance: f32,
}

pub struct D3d11Renderer {
    state: Option<D3d11DeviceState>,
    surface: Option<AttachedSurface>,
    current_video: Option<ImportedVideoFrame>,
    software_scratch: Option<D3d11SoftwareScratch>,
    software_scaler: crate::ffmpeg::SoftwareScaler,
    /// Signalled once the GPU finished the last draw that read
    /// `current_video` into a compositor-owned surface; `None` until a draw.
    current_video_fence: Option<ID3D11Query>,
    /// `MetalRendererConfig::compositor_handoff_timeout`.
    handoff_timeout: Duration,
    presented_scene: Option<PresentedScene>,
    subtitle_bitmap_cache: crate::renderer::bitmap_cache::BitmapCache<D3d11OverlayTexture>,
    subtitle_alpha_cache: Option<D3d11SubtitleAlphaCache>,
    subtitle_layout: crate::core::SubtitleLayout,
    danmaku_atlas_cache: Option<D3d11DanmakuAtlasCache>,
    danmaku_picture_cache: Option<(u64, D3d11OverlayTexture)>,
    requested_output_mode: crate::renderer::output::OutputMode,
    video_alpha_mode: VideoAlphaMode,
    upscaler_mode: LumaUpscalerMode,
    upscaler: D3d11Upscaler,
    fsr1: D3d11Fsr1,
    post_process: D3d11PostProcess,
    tone_map_cache: video_cache::ToneMapCache,
    /// NVIDIA RTX Video / Intel VSR, created on first use per device.
    /// `Err` keeps the reason it is unavailable.
    vsr: Option<std::result::Result<D3d11VideoSuperResolution, String>>,
    vsr_frames: u64,
    vsr_last_error: Option<String>,
    /// The GPU the device is on, read when the device changes.
    gpu_adapter_label: Option<String>,
    scene_upscaler_status: LumaUpscalerBackendStatus,
    next_frame_token: u64,
    hdr10_output_unavailable: bool,
    display_hdr_probe: Option<DisplayHdrProbeState>,
    output_fallback_reason: OutputFallbackReason,
    gamut_lut: TextureCache<ID3D11ShaderResourceView>,
    composition_blended: bool,
    stats: D3d11RendererStats,
}

/// Matrix-unit accelerators available beside the D3D11 renderer; the
/// upscaler measures them against scalar compute per network.
pub(crate) fn sr_accelerators(
    device: &ID3D11Device,
) -> Vec<std::result::Result<Box<dyn SrAccelerator>, String>> {
    let mut accelerators = vec![
        crate::renderer::d3d11_vk_coopmat::VkCoopMatUpscaler::new(device)
            .map(|accelerator| Box::new(accelerator) as Box<dyn SrAccelerator>)
            .map_err(|error| format!("Vulkan cooperative matrix: {error}")),
    ];
    // Shader Model 6.10 is a preview until Agility SDK 1.621; the backend
    // only initializes when ERIKA_SR_D3D12_LINALG=1 and an SDK is configured.
    if std::env::var("ERIKA_SR_D3D12_LINALG").as_deref() == Ok("1") {
        accelerators.push(
            crate::renderer::d3d11_d3d12_linalg::D3d12LinalgUpscaler::new(device)
                .map(|accelerator| {
                    Box::new(crate::renderer::d3d11_sr_select::LinalgAccelerator(
                        accelerator,
                    )) as Box<dyn SrAccelerator>
                })
                .map_err(|error| format!("D3D12 linalg: {error}")),
        );
    }
    accelerators
}

/// Planes that replace the decoded ones for presentation.
enum VideoOverride {
    /// Network output: 2x luma, chroma stays at source resolution.
    Luma(UpscaledLuma),
    /// Video processor output: both planes at the target size.
    Planes(VsrOutput),
}

impl D3d11Renderer {
    pub fn new() -> Result<Self> {
        Self::with_config(MetalRendererConfig::default())
    }

    pub fn with_config(config: MetalRendererConfig) -> Result<Self> {
        Ok(Self {
            state: None,
            surface: None,
            current_video: None,
            software_scratch: None,
            software_scaler: Default::default(),
            current_video_fence: None,
            handoff_timeout: config.compositor_handoff_timeout,
            presented_scene: None,
            subtitle_bitmap_cache: Default::default(),
            subtitle_alpha_cache: None,
            subtitle_layout: Default::default(),
            danmaku_atlas_cache: None,
            danmaku_picture_cache: None,
            requested_output_mode: config.output_mode,
            video_alpha_mode: config.video_alpha_mode,
            upscaler_mode: config.luma_upscaler,
            upscaler: D3d11Upscaler::new(sr_accelerators),
            fsr1: D3d11Fsr1::default(),
            post_process: D3d11PostProcess::default(),
            tone_map_cache: Default::default(),
            vsr: None,
            vsr_frames: 0,
            vsr_last_error: None,
            gpu_adapter_label: None,
            scene_upscaler_status: LumaUpscalerBackendStatus::Off,
            next_frame_token: 0,
            hdr10_output_unavailable: false,
            display_hdr_probe: None,
            output_fallback_reason: OutputFallbackReason::None,
            gamut_lut: TextureCache::default(),
            composition_blended: false,
            stats: D3d11RendererStats::default(),
        })
    }

    pub fn stats(&self) -> D3d11RendererStats {
        self.stats
    }

    fn retire_current_video(&mut self) -> Result<()> {
        // Compositor draws and capture readbacks install a fence for their
        // last video read. Capture can also run without an attached surface.
        // Do not grow the decoder pool or accumulate an unbounded queue of
        // AVFrames on delayed/failed fences.
        // The barrier is the last draw that read the frame, not everything
        // queued since: a hardware decoder's seek preroll can keep the GPU
        // busy for hundreds of milliseconds after it.
        if self.current_video.is_some()
            && let (Some(state), Some(fence)) =
                (self.state.as_ref(), self.current_video_fence.as_ref())
        {
            wait_for_fence(&state.context, fence, self.handoff_timeout)?;
        }
        self.current_video = None;
        self.current_video_fence = None;
        Ok(())
    }

    fn publish_flutter_texture(&mut self) -> Result<()> {
        let surface = self.surface.as_mut().expect("surface ensured");
        if !surface.flutter_texture {
            return Ok(());
        }
        let state = self.state.as_ref().expect("device ensured");
        let source = surface.output_texture.as_ref().expect("texture ensured");
        let extent = surface.metrics.physical_extent;
        let (snapshot, _) =
            create_flutter_texture_target(&state.device, extent.width, extent.height)?;
        unsafe {
            state.context.CopyResource(&snapshot, source);
        }
        // Flush only submits work. Complete the copy before another D3D device
        // opens this immutable snapshot. The extra GPU copy is texture-only.
        wait_for_gpu(&state.device, &state.context, self.handoff_timeout)?;
        surface.published_texture = Some(snapshot);
        Ok(())
    }

    fn publish_composition_blended_texture(&mut self) -> Result<()> {
        let Some(surface) = self.surface.as_mut() else {
            return Ok(());
        };
        if !surface.composition {
            return Ok(());
        }
        let state = self.state.as_ref().expect("device ensured");
        let source: ID3D11Texture2D = if matches!(surface.output_mode, D3d11OutputMode::Hdr10) {
            let Some(linear) = surface.linear_texture.as_ref() else {
                return Ok(());
            };
            linear.clone()
        } else {
            let Some(swapchain) = surface.swapchain.as_ref() else {
                return Ok(());
            };
            unsafe { swapchain.GetBuffer(0) }
                .map_err(|error| d3d_error("IDXGISwapChain1::GetBuffer(blended)", error))?
        };
        let mut src_desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { source.GetDesc(&mut src_desc) };
        let next_slot = (surface.blended_slot + 1) % surface.blended_textures.len();
        let reuse = surface.blended_textures[next_slot]
            .as_ref()
            .is_some_and(|existing| {
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                unsafe { existing.GetDesc(&mut desc) };
                desc.Width == src_desc.Width
                    && desc.Height == src_desc.Height
                    && desc.Format == src_desc.Format
            });
        if !reuse {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: src_desc.Width.max(1),
                Height: src_desc.Height.max(1),
                MipLevels: 1,
                ArraySize: 1,
                Format: src_desc.Format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut texture = None;
            unsafe {
                state
                    .device
                    .CreateTexture2D(&desc, None, Some(&mut texture))
                    .map_err(|error| {
                        d3d_error("ID3D11Device::CreateTexture2D(blended snapshot)", error)
                    })?;
            }
            surface.blended_textures[next_slot] = Some(texture.ok_or_else(|| {
                PlayerError::Renderer("d3d11: blended snapshot texture was null".to_string())
            })?);
        }
        let target = surface.blended_textures[next_slot]
            .as_ref()
            .expect("blended snapshot ensured");
        unsafe {
            state.context.CopyResource(target, &source);
            state.context.Flush();
        }
        surface.blended_slot = next_slot;
        surface.blended_generation = surface.blended_generation.wrapping_add(1).max(1);
        surface.blended_has_frame = true;
        Ok(())
    }

    fn ensure_default_device(&mut self) -> Result<()> {
        if self.state.is_some() {
            return Ok(());
        }
        let (device, context) = create_default_device()?;
        self.set_device(device, context)
    }

    fn ensure_device_for_texture(&mut self, texture: &ID3D11Texture2D) -> Result<()> {
        let frame_device = unsafe { texture.GetDevice() }
            .map_err(|error| d3d_error("ID3D11Texture2D::GetDevice", error))?;
        if self
            .state
            .as_ref()
            .is_some_and(|state| state.device.as_raw() == frame_device.as_raw())
        {
            return Ok(());
        }
        let context = unsafe { frame_device.GetImmediateContext() }
            .map_err(|error| d3d_error("ID3D11Device::GetImmediateContext", error))?;
        self.retire_current_video()?;
        self.subtitle_bitmap_cache.clear();
        self.subtitle_alpha_cache = None;
        self.danmaku_atlas_cache = None;
        self.danmaku_picture_cache = None;
        self.set_device(frame_device, context)
    }

    /// Drops the renderer state when the GPU device is gone (TDR, driver
    /// reset, adapter change) so the next call rebuilds everything through
    /// `ensure_default_device` -> `set_device`, which already re-creates the
    /// device-bound pipeline, swapchain, and targets. Without this probe a
    /// removed device poisons every later call: errors repeat forever while
    /// the host believes playback is alive.
    fn drop_device_if_removed(&mut self) {
        let removed = self
            .state
            .as_ref()
            .is_some_and(|state| unsafe { state.device.GetDeviceRemovedReason() }.is_err());
        if removed {
            self.invalidate_device();
            crate::trace::diagnostic_at(
                crate::trace::LogLevel::Warn,
                "erika d3d11: GPU device removed; renderer will rebuild on the next frame",
            );
        }
    }

    fn invalidate_device(&mut self) {
        self.tone_map_cache = Default::default();
        self.current_video = None;
        self.current_video_fence = None;
        self.subtitle_bitmap_cache.clear();
        self.subtitle_alpha_cache = None;
        self.danmaku_atlas_cache = None;
        self.danmaku_picture_cache = None;
        self.presented_scene = None;
        self.post_process.reset_device();
        self.state = None;
    }

    fn upscaler_backend_status(&self) -> LumaUpscalerBackendStatus {
        match self.upscaler_mode.family() {
            UpscalerFamily::Off => LumaUpscalerBackendStatus::Off,
            UpscalerFamily::Network if self.state.is_none() => LumaUpscalerBackendStatus::Building,
            UpscalerFamily::Network => self.upscaler.status(),
            UpscalerFamily::Spatial => self.fsr1.status(),
            UpscalerFamily::Platform
                if self.upscaler_mode == LumaUpscalerMode::PlatformVideo
                    && matches!(self.vsr, Some(Ok(_)))
                    && self.vsr_last_error.is_none() =>
            {
                LumaUpscalerBackendStatus::VideoProcessor
            }
            _ => LumaUpscalerBackendStatus::Inactive,
        }
    }

    /// Runs the selected upscaler for the current frame. Failures disable
    /// the network for the session or skip the video processor for this
    /// frame; presentation falls back to native sampling either way.
    fn upscale_current_video(
        &mut self,
        target_rect: D3d11DrawRect,
        native_luma: ID3D11ShaderResourceView,
        frame_token: u64,
    ) -> Option<VideoOverride> {
        let (device, context) = {
            let state = self.state.as_ref()?;
            (state.device.clone(), state.context.clone())
        };
        let video = self.current_video.as_ref()?;
        let (width, height) = (video.width, video.height);
        match self.upscaler_mode.family() {
            UpscalerFamily::Network => {
                let range = if video.constants.full_range != 0 {
                    LumaRange::Full
                } else {
                    LumaRange::Limited
                };
                match self.upscaler.encode(
                    &device,
                    &context,
                    &native_luma,
                    width,
                    height,
                    range,
                    Some(frame_token),
                ) {
                    Ok(output) => output.map(VideoOverride::Luma),
                    Err(error) => {
                        self.upscaler.record_runtime_failure(&error);
                        report_upscaler_failure("frame_encode", self.upscaler_mode, &error);
                        None
                    }
                }
            }
            UpscalerFamily::Spatial => {
                let target = (
                    (target_rect.width.round() as u32).clamp(width, width * 4),
                    (target_rect.height.round() as u32).clamp(height, height * 4),
                );
                match self.fsr1.encode(
                    &device,
                    &context,
                    &native_luma,
                    (width, height),
                    target,
                    Some(frame_token),
                ) {
                    Ok(output) => output.map(VideoOverride::Luma),
                    Err(error) => {
                        report_upscaler_failure("frame_encode", self.upscaler_mode, &error);
                        None
                    }
                }
            }
            UpscalerFamily::Platform if self.upscaler_mode == LumaUpscalerMode::PlatformVideo => {
                // Vendor video super resolution is specified for SDR only.
                let transfer = video.constants.source_transfer;
                if transfer == 3 || transfer == 4 || video.constants.dovi.flags[0] != 0.0 {
                    self.note_vsr_error("RTX Video / Intel VSR only process SDR video".to_string());
                    return None;
                }
                let texture = video._texture.clone();
                let array_index = video._array_index;
                let coefficients = video.constants.luma_coefficients;
                let full_range = video.constants.full_range != 0;
                let vsr = self.vsr.get_or_insert_with(|| {
                    D3d11VideoSuperResolution::new(&device).map_err(|error| error.to_string())
                });
                let vsr = match vsr {
                    Ok(vsr) => vsr,
                    Err(reason) => {
                        let reason = reason.clone();
                        self.note_vsr_error(reason);
                        return None;
                    }
                };
                let matrix = if (coefficients[0] - 0.299).abs() < 0.01 {
                    VsrMatrix::Bt601
                } else if (coefficients[0] - 0.2627).abs() < 0.01 {
                    VsrMatrix::Bt2020
                } else {
                    VsrMatrix::Bt709
                };
                let target = (
                    (target_rect.width.round() as u32).clamp(width, width * 4),
                    (target_rect.height.round() as u32).clamp(height, height * 4),
                );
                match vsr.process(
                    &context,
                    &texture,
                    array_index,
                    (width, height),
                    target,
                    VsrColorSpace { matrix, full_range },
                ) {
                    Ok(output) => {
                        self.vsr_frames = self.vsr_frames.saturating_add(1);
                        self.vsr_last_error = None;
                        Some(VideoOverride::Planes(output))
                    }
                    Err(error) => {
                        self.note_vsr_error(error.to_string());
                        None
                    }
                }
            }
            _ => None,
        }
    }

    fn poll_upscalers(&mut self) {
        let Some(device) = self.state.as_ref().map(|state| state.device.clone()) else {
            return;
        };
        match self.upscaler_mode.family() {
            UpscalerFamily::Network => self.upscaler.poll(&device),
            UpscalerFamily::Spatial => self.fsr1.poll(&device),
            _ => {}
        }
    }

    fn note_vsr_error(&mut self, reason: String) {
        if self.vsr_last_error.as_deref() != Some(reason.as_str()) {
            report_upscaler_failure(
                "frame_encode",
                self.upscaler_mode,
                &PlayerError::Renderer(reason.clone()),
            );
            self.vsr_last_error = Some(reason);
        }
    }

    fn set_device(&mut self, device: ID3D11Device, context: ID3D11DeviceContext) -> Result<()> {
        if let Ok(multithread) = device.cast::<ID3D11Multithread>() {
            unsafe {
                let _ = multithread.SetMultithreadProtected(true);
            }
        }
        let state = D3d11DeviceState::new(device, context)?;
        self.gpu_adapter_label = crate::gpu_adapter::device_adapter_label(&state.device);
        self.vsr = None;
        self.fsr1.reset();
        self.post_process.reset_device();
        if self.upscaler_mode.family() == UpscalerFamily::Network {
            if let Err(error) = self
                .upscaler
                .attach_device(&state.device, self.upscaler_mode)
            {
                report_upscaler_failure("pipeline_build", self.upscaler_mode, &error);
            }
        } else {
            let _ = self
                .upscaler
                .attach_device(&state.device, LumaUpscalerMode::Off);
        }
        // The existing swap chain belongs to the previous device; ResizeBuffers
        // cannot migrate it. Drop it so recreate_surface_targets creates a new
        // one — COM identity changes, which the host must rebind.
        if let Some(old) = self.state.as_ref() {
            if let Some(surface) = self.surface.as_mut() {
                release_backbuffer_views(&old.context, surface);
                surface.swapchain = None;
                surface.output_texture = None;
            }
        }
        // Re-upload the shared CPU bytes. An SRV is device-specific.
        self.gamut_lut = TextureCache::default();
        self.subtitle_bitmap_cache.clear();
        self.subtitle_alpha_cache = None;
        self.state = Some(state);
        self.recreate_surface_targets()?;
        Ok(())
    }

    fn recreate_surface_targets(&mut self) -> Result<()> {
        self.tone_map_cache = Default::default();
        self.presented_scene = None;
        let Some(surface) = self.surface.as_mut() else {
            return Ok(());
        };
        let Some(state) = self.state.as_ref() else {
            return Ok(());
        };
        trace("recreate_surface_targets: reset views");
        release_backbuffer_views(&state.context, surface);
        let output_mode = surface.output_mode;
        let width = surface.metrics.physical_extent.width.max(1);
        let height = surface.metrics.physical_extent.height.max(1);
        let format = output_mode.swapchain_format();
        let hwnd = surface.hwnd;
        let composition = surface.composition;

        if surface.flutter_texture {
            surface.swapchain = None;
            let (texture, render_target) =
                create_flutter_texture_target(&state.device, width, height)?;
            surface.output_texture = Some(texture);
            surface.render_target = Some(render_target);
            surface.output_mode = D3d11OutputMode::Sdr;
            self.stats.surface_width = surface.metrics.physical_extent.width;
            self.stats.surface_height = surface.metrics.physical_extent.height;
            self.stats.hdr10_output_active = false;
            return Ok(());
        }
        surface.output_texture = None;

        // Size and SDR↔HDR format changes keep the same IDXGISwapChain1 so a
        // DirectComposition visual's SetContent stays valid. Device changes
        // drop the chain in set_device before reaching here.
        let reused = if let Some(swapchain) = surface.swapchain.as_ref() {
            trace("recreate_surface_targets: ResizeBuffers");
            unsafe {
                swapchain
                    .ResizeBuffers(0, width, height, format, DXGI_SWAP_CHAIN_FLAG(0))
                    .is_ok()
            }
        } else {
            false
        };
        if !reused {
            if surface.swapchain.is_some() {
                trace("recreate_surface_targets: ResizeBuffers failed, creating new swapchain");
            } else {
                trace("recreate_surface_targets: create_swapchain");
            }
            surface.swapchain = None;
            surface.swapchain = Some(create_swapchain(
                &state.device,
                hwnd,
                width,
                height,
                format,
                composition,
                composition && self.video_alpha_mode.has_alpha(),
            )?);
        }
        let swapchain = surface.swapchain.as_ref().expect("swapchain ensured");
        configure_swapchain_color_space(swapchain, output_mode)?;
        if matches!(output_mode, D3d11OutputMode::Sdr) {
            let _ = clear_hdr_metadata(swapchain);
        }
        trace("recreate_surface_targets: create_render_target");
        surface.render_target = Some(create_render_target(&state.device, swapchain)?);
        if matches!(output_mode, D3d11OutputMode::Hdr10) {
            trace("recreate_surface_targets: create_linear_render_target");
            let (texture, render_target, shader_resource) =
                create_linear_render_target(&state.device, width, height)?;
            surface.linear_texture = Some(texture);
            surface.linear_render_target = Some(render_target);
            surface.linear_shader_resource = Some(shader_resource);
        }
        self.stats.surface_width = surface.metrics.physical_extent.width;
        self.stats.surface_height = surface.metrics.physical_extent.height;
        self.stats.hdr10_output_active = matches!(output_mode, D3d11OutputMode::Hdr10);
        Ok(())
    }

    fn composition_swapchain(&self) -> Option<&IDXGISwapChain1> {
        let surface = self.surface.as_ref()?;
        if !surface.composition {
            return None;
        }
        surface.swapchain.as_ref()
    }

    fn set_output_mode(&mut self, output_mode: D3d11OutputMode) -> Result<()> {
        let Some(surface) = self.surface.as_mut() else {
            self.stats.hdr10_output_active = false;
            return Ok(());
        };
        let output_mode = if surface.flutter_texture {
            D3d11OutputMode::Sdr
        } else {
            output_mode
        };
        if surface.output_mode == output_mode && surface.targets_ready() {
            self.stats.hdr10_output_active = matches!(output_mode, D3d11OutputMode::Hdr10);
            return Ok(());
        }
        surface.output_mode = output_mode;
        self.retire_current_video()?;
        self.recreate_surface_targets()
    }

    fn select_output_mode_for_source(
        &mut self,
        source: SourceColorState,
    ) -> Result<D3d11OutputMode> {
        let source_is_hdr = source.is_hdr();
        if source_is_hdr {
            self.stats.hdr_source_frames += 1;
        }
        // DirectComposition transparency is defined on the SDR premultiplied
        // swap-chain path. Packed-alpha assets are effects/UI content rather
        // than an HDR presentation plane, so keep their color and alpha in one
        // stable BGRA8 composition space.
        if self.video_alpha_mode.has_alpha()
            || self
                .surface
                .as_ref()
                .is_some_and(|surface| surface.flutter_texture)
        {
            self.output_fallback_reason = OutputFallbackReason::None;
            self.set_output_mode(D3d11OutputMode::Sdr)?;
            if source_is_hdr {
                self.stats.sdr_tonemap_frames += 1;
            }
            return Ok(D3d11OutputMode::Sdr);
        }
        if hdr10_requested_for_source(self.requested_output_mode, source) {
            if self.try_enable_hdr10_output(source)? {
                self.output_fallback_reason = OutputFallbackReason::None;
                self.stats.hdr10_output_frames += 1;
                return Ok(D3d11OutputMode::Hdr10);
            }
        } else {
            self.output_fallback_reason = OutputFallbackReason::None;
        }

        self.set_output_mode(D3d11OutputMode::Sdr)?;
        if source_is_hdr {
            self.stats.sdr_tonemap_frames += 1;
        }
        Ok(D3d11OutputMode::Sdr)
    }

    fn hdr10_display_active(&mut self) -> bool {
        let hwnd = self
            .surface
            .as_ref()
            .map_or(HWND::default(), |surface| surface.hwnd);
        let now = Instant::now();
        if let Some(cached) = self.display_hdr_probe
            && now.duration_since(cached.probed_at) < DISPLAY_HDR_PROBE_INTERVAL
        {
            return cached.hdr_active;
        }
        let description = display_output_description(hwnd);
        let hdr_active = display_hdr10_active(description.as_ref());
        let next = DisplayHdrProbeState {
            probed_at: now,
            hdr_active,
            monitor_known: description.is_some(),
            color_space: description.map_or(-1, |desc| desc.ColorSpace.0),
            bits_per_color: description.map_or(0, |desc| desc.BitsPerColor),
            max_luminance: description.map_or(0.0, |desc| desc.MaxLuminance),
            max_full_frame_luminance: description.map_or(0.0, |desc| desc.MaxFullFrameLuminance),
        };
        let changed = self.display_hdr_probe.is_none_or(|prev| {
            prev.hdr_active != next.hdr_active
                || prev.monitor_known != next.monitor_known
                || prev.color_space != next.color_space
                || prev.bits_per_color != next.bits_per_color
        });
        self.display_hdr_probe = Some(next);
        if changed {
            crate::trace::diagnostic(
                serde_json::json!({
                    "event": "d3d11_display_output",
                    "hdrActive": next.hdr_active,
                    "monitorKnown": next.monitor_known,
                    "colorSpace": next.color_space,
                    "bitsPerColor": next.bits_per_color,
                    "reportedMaxNits": next.max_luminance,
                    "reportedFullFrameNits": next.max_full_frame_luminance,
                })
                .to_string(),
            );
        }
        hdr_active
    }

    fn try_enable_hdr10_output(&mut self, source: SourceColorState) -> Result<bool> {
        if self.state.is_none() || self.surface.is_none() {
            return Ok(false);
        }
        if !self.hdr10_display_active() {
            self.output_fallback_reason = OutputFallbackReason::DisplayHdrUnsupported;
            return Ok(false);
        }
        if self.hdr10_output_unavailable {
            self.output_fallback_reason = OutputFallbackReason::SurfaceConfigureFailed;
            return Ok(false);
        }

        if let Err(error) = self.set_output_mode(D3d11OutputMode::Hdr10) {
            self.stats.hdr10_output_failures += 1;
            self.hdr10_output_unavailable = true;
            self.output_fallback_reason = OutputFallbackReason::SurfaceConfigureFailed;
            trace(&format!("hdr10 output unavailable: {error}"));
            self.set_output_mode(D3d11OutputMode::Sdr)?;
            return Ok(false);
        }
        if let Err(error) = self.update_hdr10_metadata(source) {
            self.stats.hdr10_metadata_failures += 1;
            self.hdr10_output_unavailable = true;
            self.output_fallback_reason = OutputFallbackReason::SurfaceConfigureFailed;
            trace(&format!("hdr10 metadata unavailable: {error}"));
            self.set_output_mode(D3d11OutputMode::Sdr)?;
            return Ok(false);
        }
        self.output_fallback_reason = OutputFallbackReason::None;
        Ok(true)
    }

    fn update_hdr10_metadata(&mut self, source: SourceColorState) -> Result<()> {
        let swapchain = self
            .surface
            .as_ref()
            .and_then(|surface| surface.swapchain.as_ref())
            .ok_or_else(|| {
                PlayerError::Renderer("d3d11: no swapchain for HDR10 metadata".into())
            })?;
        set_hdr10_metadata(swapchain, dxgi_hdr10_metadata(source))?;
        self.stats.hdr10_metadata_updates += 1;
        Ok(())
    }

    fn import_d3d11va_frame(&mut self, frame: &PlayerVideoFrame) -> Result<()> {
        let Some(texture_ref) = frame.frame.d3d11va_texture() else {
            return Err(PlayerError::Renderer(
                "d3d11: hardware frame is not a D3D11VA texture".to_string(),
            ));
        };
        let retained_frame = frame
            .frame
            .decoded_frame()
            .ok_or_else(|| {
                PlayerError::Renderer(
                    "d3d11: D3D11VA texture is missing its decoded AVFrame backing".to_string(),
                )
            })?
            .try_clone_ref()
            .map_err(|error| {
                PlayerError::Renderer(format!("d3d11: av_frame_ref failed: {error}"))
            })?;
        let source_texture = clone_d3d11_texture(texture_ref.raw_texture())?;
        let texture = self.import_texture_for_current_device(&source_texture)?;

        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };
        let texture_format = D3d11VideoTextureFormat::from_dxgi(desc.Format).ok_or_else(|| {
            PlayerError::Renderer(format!(
                "d3d11: unsupported D3D11VA texture format {:?}",
                desc.Format
            ))
        })?;
        let array_index = texture_ref.array_index();
        if array_index >= desc.ArraySize {
            return Err(PlayerError::Renderer(format!(
                "d3d11: D3D11VA array index {array_index} out of bounds for {} slices",
                desc.ArraySize
            )));
        }
        let source_color = source_color_for_frame(frame);
        let output_mode = self.select_output_mode_for_source(source_color)?;
        let target_color = output_mode.target_color_for_source(source_color);
        let visible_width = texture_ref.width().max(1).min(desc.Width.max(1));
        let visible_height = texture_ref.height().max(1).min(desc.Height.max(1));

        let state = self.state.as_ref().expect("device ensured");
        let luma = create_plane_srv(state, &texture, array_index, texture_format.luma_srv())
            .map_err(|error| d3d11va_srv_error(error, &desc, array_index))?;
        let chroma = create_plane_srv(state, &texture, array_index, texture_format.chroma_srv())
            .map_err(|error| d3d11va_srv_error(error, &desc, array_index))?;
        let frame_token = self.next_frame_token;
        self.next_frame_token = self.next_frame_token.wrapping_add(1);
        self.stats.hardware_video_frames += 1;
        self.stats.zero_copy_video_frames += 1;
        self.stats.direct_zero_copy_video_frames += 1;
        let imported = ImportedVideoFrame {
            _frame: Some(retained_frame),
            _texture: texture,
            _chroma_texture: None,
            luma,
            chroma,
            width: visible_width,
            height: visible_height,
            tex_rect: D3d11TexRect::visible_region(
                visible_width,
                visible_height,
                desc.Width,
                desc.Height,
            ),
            _array_index: array_index,
            frame_token,
            constants: constants_for_frame(source_color, texture_format, target_color)
                .packed_alpha_right(self.video_alpha_mode.has_alpha()),
            source_color,
        };
        self.retire_current_video()?;
        self.current_video = Some(imported);
        if let Some(state) = self.state.as_mut() {
            state.p010_chroma_staging = None;
        }
        Ok(())
    }

    fn try_upload_software_p010(&mut self, frame: &PlayerVideoFrame) -> Result<bool> {
        let Some(decoded) = frame.frame.decoded_frame() else {
            return Ok(false);
        };
        let Some(upload) = decoded.software_p010_upload() else {
            return Ok(false);
        };
        let (width, height) = upload.dimensions();
        let y = upload.luma();
        let Some(luma) =
            D3d11BorrowedLuma::new(decoded, (width, height), y.as_ptr(), y.stride(), width * 2)
                .map_err(|()| {
                    PlayerError::Renderer("d3d11: invalid ref-backed software P010 luma".into())
                })?
        else {
            return Ok(false);
        };
        let (width, height) = (width as u32, height as u32);

        self.ensure_default_device()?;
        let state = self.state.as_mut().expect("device ensured");
        if state.p010_upload_shader.is_none() {
            let shader = p010_upload::create_shader(&state.device)?;
            if shader.is_some() {
                trace("software P010 in-place luma upload enabled");
            }
            state.p010_upload_shader = Some(shader);
        }
        if matches!(state.p010_upload_shader, Some(None)) {
            return Ok(false);
        }

        let source_color = source_color_for_frame(frame);
        let output_mode = self.select_output_mode_for_source(source_color)?;
        let target_color = output_mode.target_color_for_source(source_color);
        let mut chroma = match self.software_scratch.take() {
            Some(D3d11SoftwareScratch::P010Chroma {
                width: w,
                height: h,
                bytes,
            }) if (w, h) == (width, height) => bytes,
            Some(D3d11SoftwareScratch::Packed(planar))
                if planar.format == PlanarPixelFormat::P010
                    && (planar.width, planar.height) == (width, height) =>
            {
                // The old packed luma allocation is no longer needed.
                planar.chroma
            }
            _ => Vec::new(),
        };
        let state = self.state.as_mut().expect("device ensured");
        let result = p010_upload::upload(state, luma, &upload, &mut chroma);
        self.software_scratch = Some(D3d11SoftwareScratch::P010Chroma {
            width,
            height,
            bytes: chroma,
        });
        let planes = match result {
            Ok(planes) => planes,
            Err(error) => {
                let state = self.state.as_mut().expect("device ensured");
                if unsafe { state.device.GetDeviceRemovedReason() }.is_err() {
                    return Err(error);
                }
                // A driver can pass the capability probe and still fail here.
                // Keep this device on the CPU path; the caller uploads this
                // frame that way.
                state.p010_upload_shader = Some(None);
                state.p010_chroma_staging = None;
                p010_upload::fallback(&error.to_string());
                return Ok(false);
            }
        };
        self.publish_software_planes(
            (width, height),
            D3d11VideoTextureFormat::P010,
            planes,
            source_color,
            target_color,
        )?;
        Ok(true)
    }

    fn upload_software_frame(&mut self, frame: &PlayerVideoFrame) -> Result<()> {
        let borrowed = frame.frame.decoded_frame().and_then(|decoded| {
            let upload = decoded.software_yuv420p_upload()?;
            let (width, height) = upload.dimensions();
            let y = upload.luma();
            let luma =
                D3d11BorrowedLuma::new(decoded, (width, height), y.as_ptr(), y.stride(), width)
                    .ok()
                    .flatten()?;
            Some((upload, luma))
        });
        if let Some((upload, luma)) = borrowed {
            self.software_scaler.clear();
            if let Some(state) = self.state.as_mut() {
                state.p010_chroma_staging = None;
            }
            let (width, height) = (frame.frame.width(), frame.frame.height());
            let pitch = width
                .div_ceil(2)
                .checked_mul(2)
                .ok_or_else(|| PlayerError::Renderer("d3d11: chroma row pitch overflow".into()))?;
            let len = (pitch as usize)
                .checked_mul(height.div_ceil(2) as usize)
                .ok_or_else(|| PlayerError::Renderer("d3d11: CPU texture size overflow".into()))?;
            let mut chroma = match self.software_scratch.take() {
                Some(D3d11SoftwareScratch::Yuv420pChroma {
                    width: w,
                    height: h,
                    bytes,
                }) if (w, h) == (width, height) => bytes,
                // Switching layouts releases the old packed Y/UV allocation;
                // borrowed Y never leaves an idle full-size luma scratch behind.
                _ => Vec::new(),
            };
            chroma.resize(len, 0);
            let result = upload
                .write_chroma_into(&mut chroma, pitch as usize)
                .ok_or_else(|| {
                    PlayerError::Renderer(format!(
                        "d3d11: unsupported software video frame format {:?}",
                        frame.frame.pixel_format()
                    ))
                })
                .and_then(|()| {
                    self.upload_software_planes(
                        PlanarPixelFormat::Nv12,
                        (width, height),
                        D3d11SoftwareLuma::Borrowed(luma),
                        &chroma,
                        source_color_for_frame(frame),
                    )
                });
            self.software_scratch = Some(D3d11SoftwareScratch::Yuv420pChroma {
                width,
                height,
                bytes: chroma,
            });
            return result;
        }
        if self.try_upload_software_p010(frame)? {
            self.software_scaler.clear();
            return Ok(());
        }
        let (mut planar, previous_chroma) = match self.software_scratch.take() {
            Some(D3d11SoftwareScratch::Packed(planar)) => (planar, None),
            previous => (
                PlanarFrame {
                    format: PlanarPixelFormat::P010,
                    width: 0,
                    height: 0,
                    luma: Vec::new(),
                    chroma: Vec::new(),
                },
                previous,
            ),
        };
        let converted = frame
            .frame
            .decoded_frame()
            .and_then(|decoded| self.software_scaler.prepare(decoded))
            .and_then(|decoded| decoded.write_planar_frame(&mut planar));
        if converted.is_none() {
            self.software_scratch = previous_chroma.or(Some(D3d11SoftwareScratch::Packed(planar)));
            return Err(PlayerError::Renderer(format!(
                "d3d11: unsupported software video frame format {:?}",
                frame.frame.pixel_format()
            )));
        }
        // A successful format switch keeps only the new packed storage.
        drop(previous_chroma);
        if let Some(state) = self.state.as_mut() {
            state.p010_chroma_staging = None;
        }
        let result = self.upload_planar_frame(&planar, source_color_for_frame(frame));
        // CreateTexture2D copies the CPU initial data before returning. GPU
        // texture ownership and retirement fences remain entirely unchanged.
        self.software_scratch = Some(D3d11SoftwareScratch::Packed(planar));
        result
    }

    fn upload_planar_frame(
        &mut self,
        planar: &PlanarFrame,
        source_color: SourceColorState,
    ) -> Result<()> {
        self.upload_software_planes(
            planar.format,
            (planar.width, planar.height),
            D3d11SoftwareLuma::Packed(&planar.luma),
            &planar.chroma,
            source_color,
        )
    }

    fn upload_software_planes(
        &mut self,
        format: PlanarPixelFormat,
        (width, height): (u32, u32),
        luma: D3d11SoftwareLuma<'_>,
        chroma: &[u8],
        source_color: SourceColorState,
    ) -> Result<()> {
        self.ensure_default_device()?;
        let output_mode = self.select_output_mode_for_source(source_color)?;
        let target_color = output_mode.target_color_for_source(source_color);
        let (texture_format, bytes_per_sample) = match format {
            PlanarPixelFormat::Nv12 => (D3d11VideoTextureFormat::Nv12, 1),
            PlanarPixelFormat::P010 => (D3d11VideoTextureFormat::P010, 2),
        };
        let state = self.state.as_ref().expect("device ensured");
        // Separate planes support odd visible dimensions and retain 10-bit HDR
        // samples without requiring hardware video-format texture support.
        let luma_pitch = width
            .checked_mul(bytes_per_sample)
            .ok_or_else(|| PlayerError::Renderer("d3d11: luma row pitch overflow".into()))?;
        let chroma_pitch = width
            .div_ceil(2)
            .checked_mul(2 * bytes_per_sample)
            .ok_or_else(|| PlayerError::Renderer("d3d11: chroma row pitch overflow".into()))?;
        let luma = match luma {
            D3d11SoftwareLuma::Packed(bytes) => create_cpu_texture(
                state,
                width,
                height,
                texture_format.luma_srv(),
                bytes,
                luma_pitch,
            )?,
            D3d11SoftwareLuma::Borrowed(luma) => {
                luma.create_texture(state, width, height, format)?
            }
        };
        let chroma = create_cpu_texture(
            state,
            width.div_ceil(2),
            height.div_ceil(2),
            texture_format.chroma_srv(),
            chroma,
            chroma_pitch,
        )?;
        self.publish_software_planes(
            (width, height),
            texture_format,
            (luma, chroma),
            source_color,
            target_color,
        )
    }

    fn publish_software_planes(
        &mut self,
        (width, height): (u32, u32),
        texture_format: D3d11VideoTextureFormat,
        (luma, chroma): (D3d11OverlayTexture, D3d11OverlayTexture),
        source_color: SourceColorState,
        target_color: TargetColorState,
    ) -> Result<()> {
        let frame_token = self.next_frame_token;
        self.retire_current_video()?;
        self.current_video = Some(ImportedVideoFrame {
            _frame: None,
            _texture: luma._texture,
            _chroma_texture: Some(chroma._texture),
            luma: luma.view,
            // Each SRV retains its underlying texture after this upload returns.
            chroma: chroma.view,
            width,
            height,
            tex_rect: D3d11TexRect::FULL,
            _array_index: 0,
            frame_token,
            constants: constants_for_frame(source_color, texture_format, target_color)
                .packed_alpha_right(self.video_alpha_mode.has_alpha()),
            source_color,
        });
        self.next_frame_token = self.next_frame_token.wrapping_add(1);
        self.stats.software_video_frames += 1;
        self.stats.cpu_video_frame_fallbacks += 1;
        Ok(())
    }

    fn import_texture_for_current_device(
        &mut self,
        texture: &ID3D11Texture2D,
    ) -> Result<ID3D11Texture2D> {
        if let Some(state) = self.state.as_ref() {
            let frame_device = unsafe { texture.GetDevice() }
                .map_err(|error| d3d_error("ID3D11Texture2D::GetDevice", error))?;
            if state.device.as_raw() == frame_device.as_raw() {
                return Ok(texture.clone());
            }
            trace(
                "switching renderer to the decoder D3D11 device to avoid unsynchronized \
                 cross-device surface reuse",
            );
        }

        self.ensure_device_for_texture(texture)?;
        Ok(texture.clone())
    }

    /// Target color state overlays are composited into: the attached surface's
    /// swapchain encoding (PQ for HDR10, sRGB otherwise).
    fn overlay_target_color(&self) -> TargetColorState {
        self.surface
            .as_ref()
            .map(|surface| surface.output_mode)
            .unwrap_or_default()
            .target_color()
    }

    fn prepare_overlay_draws_shared(
        &mut self,
        frame: Option<&OverlayFrame>,
        owner: Option<&std::sync::Arc<OverlayFrame>>,
    ) -> Result<Vec<D3d11OverlayDraw>> {
        self.prepare_overlay_draws_for_target(frame, owner, self.overlay_target_color())
    }

    fn prepare_overlay_draws_for_target(
        &mut self,
        frame: Option<&OverlayFrame>,
        owner: Option<&std::sync::Arc<OverlayFrame>>,
        target: TargetColorState,
    ) -> Result<Vec<D3d11OverlayDraw>> {
        let Some(frame) = frame else {
            self.subtitle_bitmap_cache.clear();
            self.subtitle_alpha_cache = None;
            return Ok(Vec::new());
        };
        if frame.is_empty() {
            self.subtitle_bitmap_cache.clear();
            self.subtitle_alpha_cache = None;
            return Ok(Vec::new());
        }
        self.ensure_default_device()?;
        self.stats.prepared_overlay_frames += 1;
        self.stats.prepared_overlay_subtitle_planes += frame
            .subtitle_planes
            .len()
            .saturating_add(frame.subtitle_alpha_planes.len())
            as u64;
        let viewport_w = frame.viewport.width;
        let viewport_h = frame.viewport.height;
        let mut draws = Vec::new();

        let state = self.state.as_ref().ok_or_else(|| {
            PlayerError::Renderer("D3D11 device unavailable for bitmap subtitles".into())
        })?;
        let textures = self
            .subtitle_bitmap_cache
            .prepare(&frame.subtitle_planes, |plane| {
                let texture = create_cpu_texture(
                    state,
                    plane.width,
                    plane.height,
                    DXGI_FORMAT_R8G8B8A8_UNORM,
                    &plane.rgba,
                    plane.width * 4,
                )?;
                Ok((texture, plane.rgba.len() as u64))
            })?;
        for (plane, texture) in textures {
            let (x, y, width, height) = plane.scaled_rect(viewport_w, viewport_h);
            draws.push(D3d11OverlayDraw {
                texture,
                constants: OverlayUniforms::rgba_plane(
                    x, y, width, height, viewport_w, viewport_h, target,
                ),
            });
        }

        self.append_alpha_atlas_draws(frame, owner, viewport_w, viewport_h, target, &mut draws)?;
        Ok(draws)
    }

    fn prepare_danmaku_draws(
        &mut self,
        plan: Option<&DanmakuRenderPlan>,
    ) -> Result<D3d11DanmakuDraws> {
        self.prepare_danmaku_draws_for_target(plan, self.overlay_target_color())
    }

    fn prepare_danmaku_draws_for_target(
        &mut self,
        plan: Option<&DanmakuRenderPlan>,
        target: TargetColorState,
    ) -> Result<D3d11DanmakuDraws> {
        let Some(plan) = plan else {
            return Ok(D3d11DanmakuDraws::default());
        };
        if plan.is_empty() {
            return Ok(D3d11DanmakuDraws::default());
        }
        self.ensure_default_device()?;
        let viewport_w = plan.viewport.width;
        let viewport_h = plan.viewport.height;
        let mut draws = D3d11DanmakuDraws::default();
        if let Some(atlas) = plan.atlas.as_ref().filter(|_| !plan.items.is_empty()) {
            if !atlas.is_valid() {
                return Err(PlayerError::Renderer(format!(
                    "d3d11: danmaku glyph atlas has fill={} outline={} bytes, expected at least {} for {}x{} stride {}",
                    atlas.fill_alpha.len(),
                    atlas.outline_alpha.len(),
                    atlas.required_len(),
                    atlas.width,
                    atlas.height,
                    atlas.stride
                )));
            }
            let (fill, outline) = self.prepare_danmaku_atlas_textures(atlas)?;
            draws.text = D3d11DanmakuBatch::upload(
                self.state.as_ref().expect("device ensured"),
                plan,
                fill,
                outline,
                target,
            )?;
        }
        // Preserve the existing premultiplied color-atlas path, including
        // emoji-only plans with no monochrome glyph atlas.
        if let Some(atlas) = plan
            .color_atlas
            .as_ref()
            .filter(|_| !plan.color_glyphs.is_empty())
        {
            let texture = self.prepare_danmaku_picture_texture(atlas)?;
            for glyph in &plan.color_glyphs {
                draws.pictures.push(D3d11OverlayDraw {
                    texture: texture.clone(),
                    constants: OverlayUniforms::picture_rect(
                        glyph.opacity,
                        glyph.rect,
                        glyph.tex_rect,
                        viewport_w,
                        viewport_h,
                        target,
                    ),
                });
            }
        }
        Ok(draws)
    }

    fn prepare_danmaku_picture_texture(
        &mut self,
        atlas: &DanmakuColorAtlas,
    ) -> Result<D3d11OverlayTexture> {
        if let Some((version, texture)) = &self.danmaku_picture_cache
            && *version == atlas.version
        {
            return Ok(texture.clone());
        }
        let texture = {
            let state = self.state.as_ref().expect("device ensured");
            create_cpu_texture(
                state,
                atlas.width,
                atlas.height,
                DXGI_FORMAT_R8G8B8A8_UNORM,
                &atlas.rgba,
                atlas.width * 4,
            )?
        };
        self.danmaku_picture_cache = Some((atlas.version, texture.clone()));
        Ok(texture)
    }

    fn prepare_danmaku_atlas_textures(
        &mut self,
        atlas: &DanmakuGlyphAtlas,
    ) -> Result<(D3d11OverlayTexture, D3d11OverlayTexture)> {
        if let Some(cache) = &self.danmaku_atlas_cache {
            if cache.can_reuse_for(atlas) {
                self.stats.overlay_alpha_atlas_reuses += 1;
                return Ok((cache.fill.clone(), cache.outline.clone()));
            }
        }
        let incremental = self.danmaku_atlas_cache.as_ref().and_then(|cache| {
            atlas
                .incremental_update_from(cache.version, cache.width, cache.height, cache.stride)
                .map(|update| (cache.fill.clone(), cache.outline.clone(), update.clone()))
        });
        if let Some((fill, outline, update)) = incremental {
            self.update_danmaku_atlas_texture(&fill, atlas, &atlas.fill_alpha, &update);
            self.update_danmaku_atlas_texture(&outline, atlas, &atlas.outline_alpha, &update);
            if let Some(cache) = &mut self.danmaku_atlas_cache {
                cache.version = atlas.version;
            }
            self.stats.overlay_alpha_atlas_uploads += 1;
            self.stats.overlay_alpha_atlas_reuses += 1;
            return Ok((fill, outline));
        }

        let (fill, outline) = {
            let state = self.state.as_ref().expect("device ensured");
            (
                create_cpu_texture(
                    state,
                    atlas.width,
                    atlas.height,
                    DXGI_FORMAT_R8_UNORM,
                    &atlas.fill_alpha,
                    atlas.stride as u32,
                )?,
                create_cpu_texture(
                    state,
                    atlas.width,
                    atlas.height,
                    DXGI_FORMAT_R8_UNORM,
                    &atlas.outline_alpha,
                    atlas.stride as u32,
                )?,
            )
        };
        self.stats.overlay_alpha_atlas_uploads += 1;
        self.danmaku_atlas_cache = Some(D3d11DanmakuAtlasCache {
            version: atlas.version,
            width: atlas.width,
            height: atlas.height,
            stride: atlas.stride,
            fill: fill.clone(),
            outline: outline.clone(),
        });
        Ok((fill, outline))
    }

    fn update_danmaku_atlas_texture(
        &self,
        texture: &D3d11OverlayTexture,
        atlas: &DanmakuGlyphAtlas,
        pixels: &[u8],
        update: &DanmakuAtlasUpdate,
    ) {
        let offset = update.y as usize * atlas.stride + update.x as usize;
        let update_box = D3D11_BOX {
            left: update.x,
            top: update.y,
            front: 0,
            right: update.x.saturating_add(update.width),
            bottom: update.y.saturating_add(update.height),
            back: 1,
        };
        unsafe {
            self.state
                .as_ref()
                .expect("device ensured")
                .context
                .UpdateSubresource(
                    &texture._texture,
                    0,
                    Some(&update_box as *const D3D11_BOX),
                    pixels[offset..].as_ptr().cast::<c_void>(),
                    atlas.stride as u32,
                    0,
                );
        }
    }

    fn append_alpha_atlas_draws(
        &mut self,
        frame: &OverlayFrame,
        owner: Option<&std::sync::Arc<OverlayFrame>>,
        viewport_w: u32,
        viewport_h: u32,
        target: TargetColorState,
        draws: &mut Vec<D3d11OverlayDraw>,
    ) -> Result<()> {
        let state = self.state.as_ref().expect("device ensured");
        let limit = if unsafe { state.device.GetFeatureLevel() }.0 >= D3D_FEATURE_LEVEL_11_0.0 {
            16384
        } else {
            8192 // Device creation accepts feature levels 10.0 and above.
        };
        self.append_alpha_pages_shared(frame, owner, viewport_w, viewport_h, target, draws, limit)
    }

    fn append_alpha_pages_shared(
        &mut self,
        frame: &OverlayFrame,
        owner: Option<&std::sync::Arc<OverlayFrame>>,
        viewport_w: u32,
        viewport_h: u32,
        target: TargetColorState,
        draws: &mut Vec<D3d11OverlayDraw>,
        limit: u32,
    ) -> Result<()> {
        let bitmaps = &frame.subtitle_alpha_planes;
        if bitmaps.is_empty() {
            self.subtitle_alpha_cache = None;
            return Ok(());
        }
        if let Some(cache) = &self.subtitle_alpha_cache
            && cache.key.matches(bitmaps, limit)
        {
            self.stats.overlay_alpha_atlas_reuses += cache.pages.len() as u64;
            Self::append_subtitle_alpha_draws(
                bitmaps,
                &cache.pages,
                viewport_w,
                viewport_h,
                target,
                draws,
            );
            return Ok(());
        }

        let layouts = alpha_atlas::layout(bitmaps, limit)?;
        if layouts.is_empty() {
            self.subtitle_alpha_cache = None;
            return Ok(());
        }
        let key = alpha_atlas::ContentKey::new_for_overlay(frame, owner, limit, &layouts);
        let mut pages = Vec::with_capacity(layouts.len());
        let pixel_capacity = layouts.iter().try_fold(0usize, |capacity, page| {
            page.pixel_len().map(|len| capacity.max(len))
        })?;
        // Limit spare capacity to one largest page so a small, static atlas
        // cannot retain a much larger buffer. Size fresh allocations up front.
        let mut pixels = self
            .subtitle_alpha_cache
            .as_mut()
            .map(|cache| mem::take(&mut cache.scratch))
            .filter(|pixels| {
                (pixel_capacity..=pixel_capacity.saturating_mul(2)).contains(&pixels.capacity())
            })
            .unwrap_or_else(|| Vec::with_capacity(pixel_capacity));
        for page in layouts {
            page.write_pixels(bitmaps, &mut pixels)?;
            let texture = create_cpu_texture(
                self.state.as_ref().expect("device ensured"),
                page.width,
                page.height,
                DXGI_FORMAT_R8_UNORM,
                &pixels,
                page.width,
            )?;
            // CreateTexture2D has copied initial data before returning, just
            // as when the old per-page Vec was dropped here. Only this CPU
            // scratch is reused; every GPU page remains immutable.
            self.stats.overlay_alpha_atlas_uploads += 1;
            pages.push(D3d11SubtitleAlphaPage {
                layout: page,
                texture,
            });
        }
        // Build every page before replacing the previous entry. On error the
        // old cache remains valid but is never drawn for different alpha data.
        Self::append_subtitle_alpha_draws(bitmaps, &pages, viewport_w, viewport_h, target, draws);
        self.subtitle_alpha_cache = key.map(|(key, remaining_bytes)| {
            let scratch_budget = remaining_bytes.saturating_sub(mem::size_of::<Vec<u8>>());
            let scratch = if pixels.capacity() <= scratch_budget {
                pixels.clear();
                pixels
            } else {
                Vec::new()
            };
            D3d11SubtitleAlphaCache {
                key,
                pages: pages.into_boxed_slice(),
                scratch,
            }
        });
        Ok(())
    }

    fn append_subtitle_alpha_draws(
        bitmaps: &[crate::subtitle::SubtitleAlphaBitmap],
        pages: &[D3d11SubtitleAlphaPage],
        viewport_w: u32,
        viewport_h: u32,
        target: TargetColorState,
        draws: &mut Vec<D3d11OverlayDraw>,
    ) {
        for cached in pages {
            let page = &cached.layout;
            // Pages and tiles retain libass painter order, including overlapping
            // outline/shadow/fill layers. Never sort by size or color.
            for tile in &page.tiles {
                let bitmap = &bitmaps[tile.bitmap];
                let mut constants = OverlayUniforms::alpha_atlas(
                    bitmap.color_rgba,
                    bitmap.placement.x,
                    bitmap.placement.y,
                    tile.width,
                    tile.height,
                    tile.atlas_x,
                    page.width,
                    page.height,
                    viewport_w,
                    viewport_h,
                    target,
                );
                constants.rect[0] += tile.x as f32;
                constants.rect[1] += tile.y as f32;
                constants.tex_rect[1] = 1.0 / page.height as f32;
                draws.push(D3d11OverlayDraw {
                    // Draws own COM clones: evicting the cache never mutates or
                    // releases resources still referenced by pending draws.
                    texture: cached.texture.clone(),
                    constants,
                });
            }
        }
    }

    /// Return a cached (or freshly generated) perceptual gamut LUT SRV for
    /// the given uniforms, or `None` while the fast path is active or the
    /// background generation is still pending. Callers must then mask
    /// `gamut_lut_enabled` off so the shader keeps the fast path.
    fn gamut_lut_view(
        &mut self,
        uniforms: &VideoUniforms,
    ) -> Result<Option<ID3D11ShaderResourceView>> {
        let params =
            (uniforms.gamut_lut_enabled != 0).then(|| GamutLutParams::for_uniforms(uniforms));
        self.gamut_lut
            .get_or_upload(params, Packing::Float16, |bytes| {
                let state = self.state.as_ref().ok_or_else(|| {
                    PlayerError::Renderer("gamut LUT requires a D3D11 device".into())
                })?;
                Self::upload_gamut_lut(state, bytes)
            })
    }

    fn upload_gamut_lut(
        state: &D3d11DeviceState,
        texels: &[u8],
    ) -> Result<ID3D11ShaderResourceView> {
        let initial = [D3D11_SUBRESOURCE_DATA {
            pSysMem: texels.as_ptr() as *const c_void,
            SysMemPitch: (LUT_SIZE_I * 4 * 2) as u32,
            SysMemSlicePitch: (LUT_SIZE_I * LUT_SIZE_C * 4 * 2) as u32,
        }];
        let desc = D3D11_TEXTURE3D_DESC {
            Width: LUT_SIZE_I as u32,
            Height: LUT_SIZE_C as u32,
            Depth: LUT_SIZE_H as u32,
            MipLevels: 1,
            Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut texture = None;
        unsafe {
            state
                .device
                .CreateTexture3D(&desc, Some(initial.as_ptr()), Some(&mut texture))
                .map_err(|error| d3d_error("ID3D11Device::CreateTexture3D(gamut lut)", error))?;
        }
        let resource = texture
            .ok_or_else(|| PlayerError::Renderer("D3D11 returned no gamut LUT texture".into()))?
            .cast::<ID3D11Resource>()
            .map_err(|error| d3d_error("cast to ID3D11Resource", error))?;
        let mut srv = None;
        unsafe {
            state
                .device
                .CreateShaderResourceView(&resource, None, Some(&mut srv))
                .map_err(|error| {
                    d3d_error("ID3D11Device::CreateShaderResourceView(gamut lut)", error)
                })?;
        }
        srv.ok_or_else(|| PlayerError::Renderer("D3D11 returned no gamut LUT view".into()))
    }

    fn render_video(&mut self, context: RenderFrameContext<'_>) -> Result<bool> {
        self.render_video_shared(context, None)
    }

    fn render_video_shared(
        &mut self,
        context: RenderFrameContext<'_>,
        owner: Option<&std::sync::Arc<OverlayFrame>>,
    ) -> Result<bool> {
        if self.current_video.is_none() {
            return Ok(false);
        }
        self.ensure_default_device()?;
        self.ensure_surface_ready()?;
        let flutter_texture = self
            .surface
            .as_ref()
            .expect("surface ensured")
            .flutter_texture;
        let frame_token = self
            .current_video
            .as_ref()
            .expect("video checked")
            .frame_token;
        // A network that finished building must refresh an unchanged
        // (paused) frame, so the cached scene is keyed on the backend too.
        self.poll_upscalers();
        let upscaler_status = self.upscaler_backend_status();
        if upscaler_status != self.scene_upscaler_status {
            self.scene_upscaler_status = upscaler_status;
            self.presented_scene = None;
        }
        // Keep pumping clocks/ASS/danmaku at display cadence; only suppress
        // draws whose complete visible scene already reached this surface.
        // Pending LUT work must still be polled on a paused frame.
        let post_generation = self.post_process.generation();
        // Post-process shaders may read the clock or frame number.
        if !self.gamut_lut.is_pending()
            && !self.post_process.is_enabled()
            && self.presented_scene.as_ref().is_some_and(|scene| {
                scene.matches(frame_token, self.upscaler_mode, post_generation, context)
            })
        {
            return Ok(true);
        }
        let overlay_draws = self.prepare_overlay_draws_shared(context.overlay, owner)?;
        let danmaku_draws = self.prepare_danmaku_draws(context.danmaku)?;
        let (video_width, video_height, frame_token, native_luma) = {
            let video = self.current_video.as_ref().expect("video checked");
            (
                video.width,
                video.height,
                video.frame_token,
                video.luma.clone(),
            )
        };
        let physical = self
            .surface
            .as_ref()
            .expect("surface ensured")
            .metrics
            .physical_extent;
        let logical_video_width = self.video_alpha_mode.logical_width(video_width);
        let target_rect = aspect_fit_rect(
            logical_video_width,
            video_height,
            physical.width,
            physical.height,
        );
        let upscale_requested = !self.video_alpha_mode.has_alpha()
            && self.upscaler_mode.is_enabled()
            && target_rect.width > video_width as f32;
        let mut video_constants = {
            let video = self.current_video.as_ref().expect("video checked");
            video.constants
        };
        let gamut_lut = self.gamut_lut_view(&video_constants)?;
        if gamut_lut.is_none() {
            // Background generation pending: keep the fast gamut_compress
            // path until the LUT lands.
            video_constants.gamut_lut_enabled = 0;
        }
        // Complete fallible preparation before upscaling can submit reads of
        // the decoder frame. Retain target handles across that mutable call.
        let (rtv, linear_target, fence) = {
            let state = self.state.as_ref().expect("device ensured");
            let surface = self.surface.as_ref().expect("surface ensured");
            let rtv = surface.render_target.clone().ok_or_else(|| {
                PlayerError::Renderer("d3d11: no render target attached".to_string())
            })?;
            let linear_target = if matches!(surface.output_mode, D3d11OutputMode::Hdr10) {
                Some((
                    surface.linear_render_target.clone().ok_or_else(|| {
                        PlayerError::Renderer("d3d11: no linear render target attached".to_string())
                    })?,
                    surface.linear_shader_resource.clone().ok_or_else(|| {
                        PlayerError::Renderer(
                            "d3d11: no linear shader resource attached".to_string(),
                        )
                    })?,
                ))
            } else {
                None
            };
            // Once capture installs a retirement fence, keep tracking readers
            // when HWND playback resumes, including the upscaler's reads.
            let fence =
                if surface.composition || flutter_texture || self.current_video_fence.is_some() {
                    Some(create_d3d11_event_query(&state.device)?)
                } else {
                    None
                };
            (rtv, linear_target, fence)
        };
        let video_override = if upscale_requested {
            self.upscale_current_video(target_rect, native_luma.clone(), frame_token)
        } else {
            None
        };
        let post_format = if linear_target.is_some() {
            DXGI_FORMAT_R16G16B16A16_FLOAT
        } else {
            SDR_SWAPCHAIN_FORMAT
        };
        let post_stage = self.post_process.stage();
        let (post_w, post_h) = if post_stage == PostProcessStage::Output {
            (physical.width.max(1), physical.height.max(1))
        } else {
            (
                target_rect.width.round().max(1.0) as u32,
                target_rect.height.round().max(1.0) as u32,
            )
        };
        let post_rtv = if self.post_process.is_enabled() {
            let device = self.state.as_ref().expect("device ensured").device.clone();
            self.post_process
                .prepare(&device, post_w, post_h, post_format)
        } else {
            None
        };
        let video = self.current_video.as_ref().expect("video checked");
        let state = self.state.as_ref().expect("device ensured");
        let surface = self.surface.as_ref().expect("surface ensured");
        let scene_rtv = linear_target
            .as_ref()
            .map_or(&rtv, |(linear_rtv, _)| linear_rtv);
        let clear_color = [
            0.0,
            0.0,
            0.0,
            if self.video_alpha_mode.has_alpha() {
                0.0
            } else {
                1.0
            },
        ];
        let post_main = post_rtv.is_some() && post_stage == PostProcessStage::Main;
        let upscaler = video_override
            .as_ref()
            .map(|_| (self.upscaler_mode, self.upscaler_backend_status()));
        let draw_result: Result<()> = (|| {
            let full_surface_rect = D3d11DrawRect {
                x: 0.0,
                y: 0.0,
                width: physical.width.max(1) as f32,
                height: physical.height.max(1) as f32,
            };
            let picture_target = post_rtv.as_ref().unwrap_or(scene_rtv);
            let picture_rect = if post_main {
                D3d11DrawRect {
                    x: 0.0,
                    y: 0.0,
                    width: post_w as f32,
                    height: post_h as f32,
                }
            } else {
                target_rect
            };
            let draw_video = || {
                unsafe {
                    state
                        .context
                        .ClearRenderTargetView(picture_target, &clear_color);
                }
                state.draw_video(
                    video,
                    video_constants,
                    video_override.as_ref(),
                    gamut_lut.as_ref(),
                    picture_target,
                    picture_rect,
                )
            };
            if linear_target.is_none() && video_constants.tone_maps_to_sdr() {
                let key = video_cache::Key {
                    token: frame_token,
                    lut_ready: video_constants.gamut_lut_enabled != 0,
                    upscaler,
                };
                if self.tone_map_cache.draw(
                    state,
                    picture_target,
                    post_main,
                    (physical.width.max(1), physical.height.max(1)),
                    key,
                    draw_video,
                )? {
                    self.stats.tonemap_cache_hits += 1;
                } else {
                    self.stats.tonemap_passes += 1;
                }
            } else {
                self.tone_map_cache = Default::default();
                draw_video()?;
            }
            let draw_overlays = |target| -> Result<()> {
                if !overlay_draws.is_empty() {
                    let subtitle_rect = self.subtitle_layout.select(target_rect, full_surface_rect);
                    state.draw_overlays(&overlay_draws, target, subtitle_rect)?;
                }
                if !danmaku_draws.is_empty() {
                    state.draw_danmaku(&danmaku_draws, target, full_surface_rect)?;
                }
                Ok(())
            };
            if !post_main {
                draw_overlays(picture_target)?;
            }
            if post_rtv.is_some() {
                unsafe {
                    state.context.ClearRenderTargetView(scene_rtv, &clear_color);
                }
                let rect = if post_main {
                    target_rect
                } else {
                    full_surface_rect
                };
                let post_uniforms = PostProcessUniforms::new(
                    (post_w, post_h),
                    [rect.x, rect.y, rect.width, rect.height],
                    (physical.width, physical.height),
                    self.stats.rendered_frames as f64 / 60.0,
                    self.stats.rendered_frames,
                );
                let post_viewport = D3D11_VIEWPORT {
                    TopLeftX: rect.x,
                    TopLeftY: rect.y,
                    Width: rect.width.max(1.0),
                    Height: rect.height.max(1.0),
                    MinDepth: 0.0,
                    MaxDepth: 1.0,
                };
                self.post_process
                    .draw(&state.context, scene_rtv, post_viewport, &post_uniforms);
                if post_main {
                    draw_overlays(scene_rtv)?;
                }
            }
            if let Some((_, linear_srv)) = linear_target.as_ref() {
                state.draw_encode(
                    linear_srv,
                    &rtv,
                    physical.width,
                    physical.height,
                    video.constants,
                )?;
            }
            Ok(())
        })();
        // Protect the last read even if a later pass or Present fails.
        if let Some(fence) = fence {
            unsafe { state.context.End(&fence) };
            self.current_video_fence = Some(fence);
        }
        draw_result?;
        let need_blended = surface.composition && self.composition_blended;
        let _ = (state, surface);
        if need_blended {
            self.publish_composition_blended_texture()?;
        }
        let submitted = match self
            .surface
            .as_ref()
            .expect("surface ensured")
            .swapchain
            .as_ref()
        {
            Some(swapchain) => present_swapchain(swapchain, "IDXGISwapChain1::Present1")?,
            None => true,
        };
        if flutter_texture {
            self.publish_flutter_texture()?;
        }
        // A full/occluded DXGI queue is not a successful presentation. Keep
        // the scene dirty and retry on the next tick, including while paused.
        if submitted {
            // Preparation built or verified the cache for this input. Share
            // its immutable alpha-only owner or mask snapshot, and only after
            // publication succeeds. An over-budget scene keeps the owned path.
            let alpha = self
                .subtitle_alpha_cache
                .as_ref()
                .map(|cache| &cache.key.snapshot);
            if let Some(scene) = self.presented_scene.as_mut() {
                scene.update(
                    frame_token,
                    self.upscaler_mode,
                    post_generation,
                    context,
                    alpha,
                );
            } else {
                self.presented_scene = Some(PresentedScene::new(
                    frame_token,
                    self.upscaler_mode,
                    post_generation,
                    context,
                    alpha,
                ));
            }
            self.stats.rendered_frames += 1;
        }
        if !danmaku_draws.is_empty() {
            self.stats.danmaku_passes += 1;
            self.stats.danmaku_items += danmaku_draws.len() as u64;
        }
        Ok(true)
    }

    fn ensure_surface_ready(&mut self) -> Result<()> {
        if self.surface.is_none() {
            return Err(PlayerError::Renderer(
                "d3d11: no output surface attached".to_string(),
            ));
        }
        if self
            .surface
            .as_ref()
            .is_some_and(|surface| !surface.targets_ready())
        {
            self.recreate_surface_targets()?;
        }
        Ok(())
    }

    fn render_clear(&mut self, time_seconds: f64) -> Result<()> {
        trace("render_clear: ensure_default_device");
        self.ensure_default_device()?;
        trace("render_clear: ensure_surface_ready");
        self.ensure_surface_ready()?;
        if self
            .surface
            .as_ref()
            .is_some_and(|surface| surface.flutter_texture && surface.published_texture.is_some())
            && self.presented_scene.is_none()
        {
            return Ok(());
        }
        let state = self.state.as_ref().expect("device ensured");
        let surface = self.surface.as_ref().expect("surface ensured");
        let rtv = surface
            .render_target
            .as_ref()
            .ok_or_else(|| PlayerError::Renderer("d3d11: no render target attached".to_string()))?;
        let _ = time_seconds;
        let color = [
            0.0,
            0.0,
            0.0,
            if self.video_alpha_mode.has_alpha() {
                0.0
            } else {
                1.0
            },
        ];
        unsafe {
            trace("render_clear: clear");
            state.context.ClearRenderTargetView(rtv, &color);
            trace("render_clear: present");
            if let Some(swapchain) = surface.swapchain.as_ref() {
                present_swapchain(swapchain, "IDXGISwapChain1::Present1(clear)")?;
            }
        }
        self.publish_flutter_texture()?;
        if let Some(surface) = self.surface.as_mut() {
            surface.blended_has_frame = false;
        }
        self.presented_scene = None;
        trace("render_clear: done");
        self.stats.rendered_frames += 1;
        Ok(())
    }
}

impl RendererBackend for D3d11Renderer {
    fn set_subtitle_layout(&mut self, layout: crate::core::SubtitleLayout) -> Result<()> {
        if self.subtitle_layout != layout {
            self.subtitle_layout = layout;
            self.presented_scene = None;
        }
        Ok(())
    }

    fn attach_surface(&mut self, surface: PlatformSurface) -> Result<()> {
        let (hwnd, composition, flutter_texture, metrics) = match surface {
            PlatformSurface::Wgpu(handle) => {
                if handle.kind != WgpuSurfaceKind::WindowsHwnd {
                    return Err(PlayerError::Renderer(format!(
                        "d3d11: surface kind {:?} is not supported",
                        handle.kind
                    )));
                }
                let composition = handle.output_capabilities.direct_composition;
                if !composition && handle.raw_window == 0 {
                    return Err(PlayerError::Renderer(
                        "d3d11: Windows HWND surface handle is null".to_string(),
                    ));
                }
                (
                    HWND(handle.raw_window as *mut c_void),
                    composition,
                    false,
                    handle.metrics,
                )
            }
            PlatformSurface::FlutterTexture(handle)
                if handle.kind == FlutterTextureKind::WindowsTextureRegistrar =>
            {
                (HWND::default(), false, true, handle.metrics)
            }
            PlatformSurface::FlutterTexture(handle) => {
                return Err(PlayerError::Renderer(format!(
                    "d3d11: Flutter texture kind {:?} is not supported",
                    handle.kind
                )));
            }
            PlatformSurface::Metal(_) => {
                return Err(PlayerError::Renderer(
                    "d3d11: Metal surfaces are not supported".to_string(),
                ));
            }
        };
        self.surface = Some(AttachedSurface {
            hwnd,
            composition,
            flutter_texture,
            metrics,
            output_mode: D3d11OutputMode::Sdr,
            swapchain: None,
            output_texture: None,
            published_texture: None,
            render_target: None,
            linear_texture: None,
            linear_render_target: None,
            linear_shader_resource: None,
            blended_textures: [None, None],
            blended_slot: 0,
            blended_generation: 0,
            blended_has_frame: false,
        });
        self.hdr10_output_unavailable = false;
        self.display_hdr_probe = None;
        self.output_fallback_reason = OutputFallbackReason::None;
        self.presented_scene = None;
        self.stats.attached = true;
        self.recreate_surface_targets()?;
        self.render_clear(0.0)
    }

    fn detach_surface(&mut self) -> Result<()> {
        self.software_scaler.clear();
        self.software_scratch = None;
        // Keep `current_video` alive across surface switches (matching Metal
        // and Wgpu) so a paused video immediately redraws when re-attached to
        // another view (for example full player <-> mini player). Wait on the
        // last draw fence first so the retiring swapchain is no longer reading
        // the frame textures before we drop the surface.
        if self.current_video.is_some()
            && let (Some(state), Some(fence)) =
                (self.state.as_ref(), self.current_video_fence.as_ref())
        {
            wait_for_fence(&state.context, fence, self.handoff_timeout)?;
        }
        self.current_video_fence = None;
        self.presented_scene = None;
        self.tone_map_cache = Default::default();
        self.surface = None;
        self.display_hdr_probe = None;
        self.output_fallback_reason = OutputFallbackReason::None;
        self.subtitle_bitmap_cache.clear();
        self.subtitle_alpha_cache = None;
        self.danmaku_atlas_cache = None;
        self.danmaku_picture_cache = None;
        self.stats.attached = false;
        self.stats.surface_width = 0;
        self.stats.surface_height = 0;
        Ok(())
    }

    fn resize_surface(&mut self, metrics: SurfaceMetrics) -> Result<()> {
        let Some(surface) = self.surface.as_mut() else {
            return Err(PlayerError::Renderer(
                "d3d11: no output surface attached".to_string(),
            ));
        };
        if surface.metrics.physical_extent == metrics.physical_extent {
            surface.metrics = metrics;
            return Ok(());
        }
        surface.metrics = metrics;
        self.hdr10_output_unavailable = false;
        self.display_hdr_probe = None;
        self.output_fallback_reason = OutputFallbackReason::None;
        self.presented_scene = None;
        let flutter_texture = surface.flutter_texture;
        self.recreate_surface_targets()?;
        if flutter_texture && self.current_video.is_none() {
            self.render_clear(0.0)?;
        }
        Ok(())
    }

    fn render_test_frame(&mut self, time_seconds: f64) -> Result<()> {
        // PQ code value zero is black, so the current clear-only test frame
        // can safely bypass the scene-linear intermediate target.
        self.render_clear(time_seconds)
    }

    fn upload_player_frame(&mut self, frame: &PlayerVideoFrame) -> Result<()> {
        self.drop_device_if_removed();
        if frame.frame.d3d11va_texture().is_some() {
            self.software_scaler.clear();
            self.software_scratch = None;
            let result = self.import_d3d11va_frame(frame);
            if result.is_err() {
                self.stats.import_failures += 1;
            }
            return result;
        }
        if frame.frame.has_hw_frames_context() {
            self.stats.hardware_video_frames += 1;
            return Err(PlayerError::Renderer(
                "d3d11: hardware frame is not importable as D3D11VA".to_string(),
            ));
        }
        self.upload_software_frame(frame)
    }

    fn clear_current_frame(&mut self) -> Result<()> {
        self.retire_current_video()?;
        self.software_scaler.clear();
        self.software_scratch = None;
        self.gamut_lut.cancel_pending();
        self.tone_map_cache = Default::default();
        if let Some(state) = self.state.as_mut() {
            state.p010_chroma_staging = None;
        }
        self.subtitle_bitmap_cache.clear();
        self.subtitle_alpha_cache = None;
        self.danmaku_atlas_cache = None;
        self.danmaku_picture_cache = None;
        if self.surface.is_some() {
            self.render_clear(0.0)?;
        }
        Ok(())
    }

    fn preserve_current_frame_for_transition(&mut self) -> Result<()> {
        Ok(())
    }

    fn advance_empty_danmaku_scene(&mut self, previous_generation: u64, generation: u64) {
        if self
            .surface
            .as_ref()
            .is_some_and(|surface| surface.swapchain.is_some() && !surface.flutter_texture)
            && let Some(scene) = self.presented_scene.as_mut()
            && scene.generation == previous_generation
            && scene
                .danmaku
                .as_ref()
                .is_none_or(DanmakuRenderPlan::is_empty)
        {
            scene.generation = generation;
        }
    }

    fn render_current_frame(&mut self, context: RenderFrameContext<'_>) -> Result<bool> {
        self.drop_device_if_removed();
        self.render_video(context)
    }

    fn capture_current_frame(
        &mut self,
        context: RenderFrameContext<'_>,
        width: u32,
        height: u32,
    ) -> Result<Option<crate::core::RendererFrameCapture>> {
        self.drop_device_if_removed();
        self.capture_rgba(context, width, height)
    }

    fn prefers_shared_overlay(&self) -> bool {
        true
    }

    fn render_current_frame_shared(
        &mut self,
        context: RenderFrameContext<'_>,
        owner: &std::sync::Arc<OverlayFrame>,
    ) -> Result<bool> {
        self.drop_device_if_removed();
        self.render_video_shared(context, Some(owner))
    }

    fn resource_stats(&self) -> RendererResourceStats {
        let upscaler_bytes = self.upscaler.allocated_bytes() + self.fsr1.allocated_bytes();
        let video_frame_bytes = self.tone_map_cache.allocated_bytes();
        RendererResourceStats {
            video_frame_bytes,
            upscaler_bytes,
            overlay_atlas_bytes: self.subtitle_bitmap_cache.texture_bytes(),
            renderer_tracked_bytes: upscaler_bytes
                .saturating_add(video_frame_bytes)
                .saturating_add(self.software_scaler.buffer_bytes())
                .saturating_add(
                    self.software_scratch
                        .as_ref()
                        .map_or(0, D3d11SoftwareScratch::bytes),
                )
                .saturating_add(self.subtitle_bitmap_cache.tracked_bytes()),
            ..RendererResourceStats::default()
        }
    }

    fn runtime_stats(&self) -> RendererRuntimeStats {
        RendererRuntimeStats {
            surface_width: self.stats.surface_width,
            surface_height: self.stats.surface_height,
            rendered_frames: self.stats.rendered_frames,
            attached: self.stats.attached,
            prepared_overlay_frames: self.stats.prepared_overlay_frames,
            prepared_overlay_subtitle_planes: self.stats.prepared_overlay_subtitle_planes,
            danmaku_passes: self.stats.danmaku_passes,
            danmaku_draw_items: self.stats.danmaku_items,
            overlay_alpha_atlas_uploads: self.stats.overlay_alpha_atlas_uploads,
            overlay_alpha_atlas_reuses: self.stats.overlay_alpha_atlas_reuses,
            software_video_frames: self.stats.software_video_frames,
            hardware_video_frames: self.stats.hardware_video_frames,
            zero_copy_video_frames: self.stats.zero_copy_video_frames,
            direct_zero_copy_video_frames: self.stats.direct_zero_copy_video_frames,
            shared_handle_video_frames: self.stats.shared_handle_video_frames,
            cpu_video_frame_fallbacks: self.stats.cpu_video_frame_fallbacks,
            hdr_source_frames: self.stats.hdr_source_frames,
            hdr10_output_frames: self.stats.hdr10_output_frames,
            sdr_tonemap_frames: self.stats.sdr_tonemap_frames,
            tonemap_passes: self.stats.tonemap_passes,
            tonemap_cache_hits: self.stats.tonemap_cache_hits,
            hdr10_metadata_updates: self.stats.hdr10_metadata_updates,
            hdr10_metadata_failures: self.stats.hdr10_metadata_failures,
            hdr10_output_failures: self.stats.hdr10_output_failures,
            hdr10_output_active: self.stats.hdr10_output_active,
            upscaler_mode: self.upscaler_mode,
            upscaler_backend: self.upscaler_backend_status(),
            upscaler_fallbacks: self.upscaler.fallback_count(),
            upscaled_frames: self.upscaler.upscaled_frames() + self.vsr_frames + self.fsr1.frames(),
            last_upscaler_encode_duration: self.upscaler.last_encode_duration(),
            last_gpu_duration: self.upscaler.last_gpu_duration(),
            ..Default::default()
        }
    }

    fn output_status(&self) -> OutputRuntimeStatus {
        let hdr10_active = self.stats.hdr10_output_active;
        OutputRuntimeStatus {
            requested_mode: self.requested_output_mode,
            active_encoding: if hdr10_active {
                ActiveOutputEncoding::Hdr10Pq
            } else {
                ActiveOutputEncoding::SdrSrgb
            },
            surface_format: if hdr10_active {
                OutputSurfaceFormat::TenBitUnorm
            } else {
                OutputSurfaceFormat::EightBitUnorm
            },
            native_data_space: -1,
            requested_headroom: self.requested_output_mode.headroom(),
            active_headroom: if hdr10_active { 10_000.0 / 203.0 } else { 1.0 },
            active_headroom_known: self.stats.attached,
            extended_linear_active: false,
            fallback_reason: if hdr10_active {
                OutputFallbackReason::None
            } else {
                self.output_fallback_reason
            },
            fallback_count: self.stats.hdr10_output_failures,
            data_space_failures: self.stats.hdr10_output_failures,
            headroom_updates: self.stats.hdr10_metadata_updates,
            extended_linear_frames: 0,
        }
    }

    fn set_luma_upscaler(&mut self, mode: LumaUpscalerMode) {
        self.upscaler_mode = mode;
        if let Some(state) = self.state.as_ref() {
            let network = if mode.family() == UpscalerFamily::Network {
                mode
            } else {
                LumaUpscalerMode::Off
            };
            if let Err(error) = self.upscaler.set_mode(&state.device, network) {
                report_upscaler_failure("mode_switch", mode, &error);
            }
            if mode.family() == UpscalerFamily::Platform && mode != LumaUpscalerMode::PlatformVideo
            {
                report_upscaler_failure(
                    "mode_switch",
                    mode,
                    &PlayerError::Renderer(format!("{} is not available on Windows", mode.label())),
                );
            }
        }
    }

    fn gpu_adapter_label(&self) -> Option<String> {
        self.gpu_adapter_label.clone()
    }

    fn upscaler_status_detail(&self) -> (Option<String>, Option<&'static str>) {
        match self.upscaler_mode.family() {
            UpscalerFamily::Off => (None, None),
            UpscalerFamily::Network => (self.upscaler.reason(), Some(self.upscaler.engine())),
            UpscalerFamily::Spatial => (self.fsr1.last_failure().map(str::to_string), Some("fsr1")),
            UpscalerFamily::Platform if self.upscaler_mode == LumaUpscalerMode::PlatformVideo => {
                match &self.vsr {
                    Some(Ok(vsr)) => (
                        self.vsr_last_error.clone(),
                        Some(match vsr.vendor() {
                            crate::renderer::d3d11_vsr::VsrVendor::Nvidia => "nvidia_rtx_video",
                            crate::renderer::d3d11_vsr::VsrVendor::Intel => "intel_vsr",
                        }),
                    ),
                    Some(Err(reason)) => (Some(reason.clone()), None),
                    None => (self.vsr_last_error.clone(), None),
                }
            }
            UpscalerFamily::Platform => (
                Some(format!(
                    "{} is not available on Windows",
                    self.upscaler_mode.label()
                )),
                None,
            ),
        }
    }

    fn set_custom_upscaler_model(
        &mut self,
        model: Option<std::sync::Arc<crate::renderer::sr::model::SrModel>>,
    ) {
        self.tone_map_cache = Default::default();
        self.presented_scene = None;
        match self.state.as_ref() {
            Some(state) => self.upscaler.set_custom_model(&state.device, model),
            None => self.upscaler.store_custom_model(model),
        }
    }

    fn supported_upscalers(&self) -> UpscalerCapabilities {
        let vendor = match self.state.as_ref() {
            Some(state) => crate::renderer::d3d11_vsr::detect_vendor(&state.device),
            None => crate::renderer::d3d11_vsr::probe_default_vendor(),
        };
        capabilities_for_vendor(vendor)
    }

    fn set_post_process_shader(&mut self, shader: Option<std::sync::Arc<PostProcessShader>>) {
        self.presented_scene = None;
        self.post_process.set_shader(shader);
    }

    fn post_process_status(&self) -> PostProcessRuntimeInfo {
        self.post_process.status_info()
    }

    fn composition_swapchain_ptr(&self) -> Option<*mut std::ffi::c_void> {
        Some(Interface::as_raw(self.composition_swapchain()?))
    }

    fn composition_swapchain_iunknown(&self) -> Option<*mut std::ffi::c_void> {
        let unknown: IUnknown = self.composition_swapchain()?.cast().ok()?;
        Some(unknown.into_raw())
    }

    fn windows_flutter_texture_iunknown(&self) -> Option<*mut std::ffi::c_void> {
        let surface = self.surface.as_ref()?;
        if !surface.flutter_texture {
            return None;
        }
        let unknown: IUnknown = surface.published_texture.as_ref()?.cast().ok()?;
        Some(unknown.into_raw())
    }

    fn set_composition_blended(&mut self, enabled: bool) {
        if self.composition_blended == enabled {
            return;
        }
        self.composition_blended = enabled;
        if enabled {
            // Force the next render tick to redraw even when paused so the
            // blended composition surface immediately receives the current frame.
            self.presented_scene = None;
        } else if let Some(surface) = self.surface.as_mut() {
            surface.blended_textures = [None, None];
            surface.blended_has_frame = false;
        }
    }

    fn composition_blended_texture(&self) -> Option<(*mut std::ffi::c_void, u64)> {
        let surface = self.surface.as_ref()?;
        if !surface.composition || !surface.blended_has_frame {
            return None;
        }
        let texture = surface.blended_textures[surface.blended_slot].as_ref()?;
        Some((Interface::as_raw(texture), surface.blended_generation))
    }
}

impl D3d11DeviceState {
    fn new(device: ID3D11Device, context: ID3D11DeviceContext) -> Result<Self> {
        let vertex_blob = compile_shader("vs_main", "vs_4_0")?;
        let pixel_blob = compile_shader("ps_main", "ps_4_0")?;
        let encode_pixel_blob = compile_shader("encode_ps_main", "ps_4_0")?;
        let overlay_vertex_blob =
            compile_shader_source(OVERLAY_SHADER_SOURCE, "overlay_vs_main", "vs_4_0")?;
        let overlay_pixel_blob =
            compile_shader_source(OVERLAY_SHADER_SOURCE, "overlay_ps_main", "ps_4_0")?;
        let vertex_shader = {
            let mut shader = None;
            unsafe {
                device
                    .CreateVertexShader(blob_bytes(&vertex_blob), None, Some(&mut shader))
                    .map_err(|error| d3d_error("ID3D11Device::CreateVertexShader", error))?;
            }
            shader.ok_or_else(|| {
                PlayerError::Renderer("d3d11: CreateVertexShader returned null".to_string())
            })?
        };
        let pixel_shader = {
            let mut shader = None;
            unsafe {
                device
                    .CreatePixelShader(blob_bytes(&pixel_blob), None, Some(&mut shader))
                    .map_err(|error| d3d_error("ID3D11Device::CreatePixelShader", error))?;
            }
            shader.ok_or_else(|| {
                PlayerError::Renderer("d3d11: CreatePixelShader returned null".to_string())
            })?
        };
        let encode_pixel_shader = {
            let mut shader = None;
            unsafe {
                device
                    .CreatePixelShader(blob_bytes(&encode_pixel_blob), None, Some(&mut shader))
                    .map_err(|error| d3d_error("ID3D11Device::CreatePixelShader(encode)", error))?;
            }
            shader.ok_or_else(|| {
                PlayerError::Renderer("d3d11: CreatePixelShader(encode) returned null".to_string())
            })?
        };
        let overlay_vertex_shader = {
            let mut shader = None;
            unsafe {
                device
                    .CreateVertexShader(blob_bytes(&overlay_vertex_blob), None, Some(&mut shader))
                    .map_err(|error| {
                        d3d_error("ID3D11Device::CreateVertexShader(overlay)", error)
                    })?;
            }
            shader.ok_or_else(|| {
                PlayerError::Renderer(
                    "d3d11: CreateVertexShader(overlay) returned null".to_string(),
                )
            })?
        };
        let overlay_pixel_shader = {
            let mut shader = None;
            unsafe {
                device
                    .CreatePixelShader(blob_bytes(&overlay_pixel_blob), None, Some(&mut shader))
                    .map_err(|error| {
                        d3d_error("ID3D11Device::CreatePixelShader(overlay)", error)
                    })?;
            }
            shader.ok_or_else(|| {
                PlayerError::Renderer("d3d11: CreatePixelShader(overlay) returned null".to_string())
            })?
        };
        let input_layout = create_input_layout(&device, &vertex_blob)?;
        let vertex_buffer = create_vertex_buffer(&device)?;
        let constants = create_constants_buffer(&device)?;
        let sampler = create_sampler(&device)?;
        let overlay_constants = create_overlay_constants_buffer(&device)?;
        let overlay_sampler = create_sampler(&device)?;
        let overlay_blend = create_overlay_blend_state(&device)?;
        let danmaku_pipeline = D3d11DanmakuPipeline::new(&device)?;
        Ok(Self {
            device,
            context,
            vertex_shader,
            pixel_shader,
            encode_pixel_shader,
            input_layout,
            vertex_buffer,
            constants,
            sampler,
            overlay_vertex_shader,
            overlay_pixel_shader,
            overlay_constants,
            overlay_sampler,
            overlay_blend,
            danmaku_pipeline,
            p010_upload_shader: None,
            p010_chroma_staging: None,
        })
    }

    /// Draw the imported video frame. `constants` is the per-frame uniform
    /// payload the caller already resolved (including any
    /// `gamut_lut_enabled` mask for a still-generating LUT); the stored
    /// `ImportedVideoFrame.constants` is left untouched so a later present
    /// can re-enable the LUT once it lands.
    fn draw_video(
        &self,
        video: &ImportedVideoFrame,
        constants: VideoUniforms,
        video_override: Option<&VideoOverride>,
        gamut_lut: Option<&ID3D11ShaderResourceView>,
        render_target: &ID3D11RenderTargetView,
        target: D3d11DrawRect,
    ) -> Result<()> {
        let viewport = D3D11_VIEWPORT {
            TopLeftX: target.x,
            TopLeftY: target.y,
            Width: target.width.max(1.0),
            Height: target.height.max(1.0),
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let stride = mem::size_of::<VideoVertex>() as u32;
        let offset = 0u32;
        let vertices = video_vertices(D3d11TexRect::FULL);
        // Upscaled planes cover exactly the visible region.
        let (luma_view, luma_scale) = match video_override {
            Some(VideoOverride::Luma(luma)) => (luma.view.clone(), [1.0, 1.0]),
            Some(VideoOverride::Planes(planes)) => (planes.luma.clone(), [1.0, 1.0]),
            None => (
                video.luma.clone(),
                [video.tex_rect.width, video.tex_rect.height],
            ),
        };
        let (chroma_view, chroma_scale) = match video_override {
            Some(VideoOverride::Planes(planes)) => (planes.chroma.clone(), [1.0, 1.0]),
            _ => (
                video.chroma.clone(),
                [video.tex_rect.width, video.tex_rect.height],
            ),
        };
        let constants = D3d11VideoConstants {
            common: constants,
            texture_scales: [
                luma_scale[0],
                luma_scale[1],
                chroma_scale[0],
                chroma_scale[1],
            ],
        };
        unsafe {
            self.context.UpdateSubresource(
                &self.vertex_buffer,
                0,
                None,
                vertices.as_ptr() as *const c_void,
                0,
                0,
            );
            self.context.UpdateSubresource(
                &self.constants,
                0,
                None,
                &constants as *const _ as *const c_void,
                0,
                0,
            );
            self.context.RSSetViewports(Some(&[viewport]));
            self.context
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            self.context.IASetInputLayout(&self.input_layout);
            self.context.IASetVertexBuffers(
                0,
                1,
                Some(&Some(self.vertex_buffer.clone())),
                Some(&stride),
                Some(&offset),
            );
            self.context.VSSetShader(&self.vertex_shader, None);
            self.context.PSSetShader(&self.pixel_shader, None);
            self.context
                .PSSetConstantBuffers(0, Some(&[Some(self.constants.clone())]));
            let srvs = [Some(luma_view), Some(chroma_view), gamut_lut.cloned()];
            self.context.PSSetShaderResources(0, Some(&srvs));
            self.context
                .PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            self.context
                .OMSetRenderTargets(Some(&[Some(render_target.clone())]), None);
            self.context.OMSetBlendState(None, None, u32::MAX);
            self.context.Draw(6, 0);
            self.context
                .PSSetShaderResources(0, Some(&[None, None, None]));
        }
        Ok(())
    }

    fn draw_overlays(
        &self,
        draws: &[D3d11OverlayDraw],
        render_target: &ID3D11RenderTargetView,
        target: D3d11DrawRect,
    ) -> Result<()> {
        if draws.is_empty() {
            return Ok(());
        }
        let viewport = D3D11_VIEWPORT {
            TopLeftX: target.x,
            TopLeftY: target.y,
            Width: target.width.max(1.0),
            Height: target.height.max(1.0),
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let stride = mem::size_of::<VideoVertex>() as u32;
        let offset = 0u32;
        let blend_factor = [0.0f32; 4];
        let vertices = video_vertices(D3d11TexRect::FULL);
        unsafe {
            self.context.UpdateSubresource(
                &self.vertex_buffer,
                0,
                None,
                vertices.as_ptr() as *const c_void,
                0,
                0,
            );
            self.context.RSSetViewports(Some(&[viewport]));
            self.context
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            self.context.IASetInputLayout(&self.input_layout);
            self.context.IASetVertexBuffers(
                0,
                1,
                Some(&Some(self.vertex_buffer.clone())),
                Some(&stride),
                Some(&offset),
            );
            self.context.VSSetShader(&self.overlay_vertex_shader, None);
            self.context.PSSetShader(&self.overlay_pixel_shader, None);
            self.context
                .VSSetConstantBuffers(0, Some(&[Some(self.overlay_constants.clone())]));
            self.context
                .PSSetConstantBuffers(0, Some(&[Some(self.overlay_constants.clone())]));
            self.context
                .PSSetSamplers(0, Some(&[Some(self.overlay_sampler.clone())]));
            self.context
                .OMSetRenderTargets(Some(&[Some(render_target.clone())]), None);
            self.context
                .OMSetBlendState(&self.overlay_blend, Some(&blend_factor), u32::MAX);
            for draw in draws {
                self.context.UpdateSubresource(
                    &self.overlay_constants,
                    0,
                    None,
                    &draw.constants as *const _ as *const c_void,
                    0,
                    0,
                );
                self.context
                    .PSSetShaderResources(0, Some(&[Some(draw.texture.view.clone())]));
                self.context.Draw(6, 0);
            }
            self.context.PSSetShaderResources(0, Some(&[None]));
            self.context.OMSetBlendState(None, None, u32::MAX);
        }
        Ok(())
    }

    fn draw_danmaku(
        &self,
        draws: &D3d11DanmakuDraws,
        render_target: &ID3D11RenderTargetView,
        target_rect: D3d11DrawRect,
    ) -> Result<()> {
        if let Some(text) = &draws.text {
            self.danmaku_pipeline
                .draw(self, text, render_target, target_rect);
        }
        if !draws.pictures.is_empty() {
            self.draw_overlays(&draws.pictures, render_target, target_rect)?;
        }
        Ok(())
    }

    fn draw_encode(
        &self,
        scene: &ID3D11ShaderResourceView,
        render_target: &ID3D11RenderTargetView,
        width: u32,
        height: u32,
        mut constants: VideoUniforms,
    ) -> Result<()> {
        constants.scene_linear = 0;
        let constants = D3d11VideoConstants {
            common: constants,
            texture_scales: [1.0; 4],
        };
        let viewport = D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: width.max(1) as f32,
            Height: height.max(1) as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let stride = mem::size_of::<VideoVertex>() as u32;
        let offset = 0u32;
        let vertices = video_vertices(D3d11TexRect::FULL);
        unsafe {
            self.context.UpdateSubresource(
                &self.vertex_buffer,
                0,
                None,
                vertices.as_ptr() as *const c_void,
                0,
                0,
            );
            self.context.UpdateSubresource(
                &self.constants,
                0,
                None,
                &constants as *const _ as *const c_void,
                0,
                0,
            );
            self.context.RSSetViewports(Some(&[viewport]));
            self.context
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            self.context.IASetInputLayout(&self.input_layout);
            self.context.IASetVertexBuffers(
                0,
                1,
                Some(&Some(self.vertex_buffer.clone())),
                Some(&stride),
                Some(&offset),
            );
            self.context.VSSetShader(&self.vertex_shader, None);
            self.context.PSSetShader(&self.encode_pixel_shader, None);
            self.context
                .PSSetConstantBuffers(0, Some(&[Some(self.constants.clone())]));
            self.context
                .PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            // Unbind the scene texture as an RTV before exposing it as an SRV.
            self.context
                .OMSetRenderTargets(Some(&[Some(render_target.clone())]), None);
            self.context.OMSetBlendState(None, None, u32::MAX);
            self.context
                .PSSetShaderResources(0, Some(&[Some(scene.clone())]));
            self.context.Draw(6, 0);
            // The same texture becomes an RTV again on the next frame.
            self.context.PSSetShaderResources(0, Some(&[None]));
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum D3d11VideoTextureFormat {
    Nv12,
    P010,
}

impl D3d11VideoTextureFormat {
    fn from_dxgi(format: DXGI_FORMAT) -> Option<Self> {
        if format == DXGI_FORMAT_NV12 {
            Some(Self::Nv12)
        } else if format == DXGI_FORMAT_P010 {
            Some(Self::P010)
        } else {
            None
        }
    }

    fn luma_srv(self) -> DXGI_FORMAT {
        match self {
            Self::Nv12 => DXGI_FORMAT_R8_UNORM,
            Self::P010 => DXGI_FORMAT_R16_UNORM,
        }
    }

    fn chroma_srv(self) -> DXGI_FORMAT {
        match self {
            Self::Nv12 => DXGI_FORMAT_R8G8_UNORM,
            Self::P010 => DXGI_FORMAT_R16G16_UNORM,
        }
    }
}

fn aspect_fit_rect(
    source_width: u32,
    source_height: u32,
    target_width: u32,
    target_height: u32,
) -> D3d11DrawRect {
    let rect =
        PresentationLayout::aspect_fit(source_width, source_height, target_width, target_height)
            .presentation_rect();
    D3d11DrawRect {
        x: rect.x,
        y: rect.y,
        width: rect.width,
        height: rect.height,
    }
}

fn create_default_device() -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    trace("create_default_device: D3D11CreateDevice");
    let feature_levels = [
        D3D_FEATURE_LEVEL_11_1,
        D3D_FEATURE_LEVEL_11_0,
        D3D_FEATURE_LEVEL_10_1,
        D3D_FEATURE_LEVEL_10_0,
    ];
    let mut device = None;
    let mut context = None;
    let mut selected = D3D_FEATURE_LEVEL(0);
    // The host may name an adapter; otherwise the system default is used.
    let adapter: Option<IDXGIAdapter> =
        crate::gpu_adapter::preferred_adapter().and_then(|(adapter, _)| adapter.cast().ok());
    unsafe {
        D3D11CreateDevice(
            adapter.as_ref(),
            if adapter.is_some() {
                D3D_DRIVER_TYPE_UNKNOWN
            } else {
                D3D_DRIVER_TYPE_HARDWARE
            },
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&feature_levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            Some(&mut selected),
            Some(&mut context),
        )
        .map_err(|error| d3d_error("D3D11CreateDevice", error))?;
    }
    let device =
        device.ok_or_else(|| PlayerError::Renderer("d3d11: device was null".to_string()))?;
    let context =
        context.ok_or_else(|| PlayerError::Renderer("d3d11: context was null".to_string()))?;
    trace("create_default_device: done");
    Ok((device, context))
}

fn create_swapchain(
    device: &ID3D11Device,
    hwnd: HWND,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    composition: bool,
    premultiplied_alpha: bool,
) -> Result<IDXGISwapChain1> {
    trace("create_swapchain: cast IDXGIDevice");
    let dxgi_device: IDXGIDevice = device
        .cast()
        .map_err(|error| d3d_error("ID3D11Device::cast<IDXGIDevice>", error))?;
    trace("create_swapchain: get adapter");
    let adapter: IDXGIAdapter = unsafe { dxgi_device.GetAdapter() }
        .map_err(|error| d3d_error("IDXGIDevice::GetAdapter", error))?;
    trace("create_swapchain: get factory");
    let factory: IDXGIFactory2 = unsafe { adapter.GetParent() }
        .map_err(|error| d3d_error("IDXGIAdapter::GetParent<IDXGIFactory2>", error))?;
    let desc = DXGI_SWAP_CHAIN_DESC1 {
        Width: width.max(1),
        Height: height.max(1),
        Format: format,
        Stereo: false.into(),
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        BufferCount: 2,
        Scaling: DXGI_SCALING_STRETCH,
        SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
        AlphaMode: if premultiplied_alpha {
            DXGI_ALPHA_MODE_PREMULTIPLIED
        } else {
            DXGI_ALPHA_MODE_IGNORE
        },
        Flags: 0,
    };
    let swapchain = if composition {
        trace("create_swapchain: CreateSwapChainForComposition");
        unsafe { factory.CreateSwapChainForComposition(device, &desc, None) }
            .map_err(|error| d3d_error("IDXGIFactory2::CreateSwapChainForComposition", error))?
    } else {
        trace("create_swapchain: CreateSwapChainForHwnd");
        unsafe { factory.CreateSwapChainForHwnd(device, hwnd, &desc, None, None) }
            .map_err(|error| d3d_error("IDXGIFactory2::CreateSwapChainForHwnd", error))?
    };
    trace("create_swapchain: done");
    Ok(swapchain)
}

/// Returns whether the requested output mode allows promoting a PQ source to
/// HDR10 (still subject to the presenting display actually running in HDR).
///
/// Matches `output::negotiate_output_mode`: `Sdr` never promotes, `Auto` defers
/// to the presenting display regardless of whether the embedder set a headroom
/// cap, and explicit `AppleEdr` / `ExtendedLinear` requests require headroom
/// above SDR white.
fn hdr10_requested_for_source(
    requested: crate::renderer::output::OutputMode,
    source: SourceColorState,
) -> bool {
    if !matches!(source.transfer, TransferFunction::Pq) {
        return false;
    }
    match requested {
        crate::renderer::output::OutputMode::Sdr => false,
        crate::renderer::output::OutputMode::Auto { .. } => true,
        crate::renderer::output::OutputMode::AppleEdr { headroom }
        | crate::renderer::output::OutputMode::ExtendedLinear { headroom } => headroom > 1.0,
    }
}

/// Windows presents HDR only when desktop advanced color is enabled on the
/// output owning the window. `IDXGISwapChain3::CheckColorSpaceSupport`
/// describes the swap chain rather than the display and still reports HDR10 as
/// presentable on an SDR desktop.
fn display_hdr10_active(description: Option<&DXGI_OUTPUT_DESC1>) -> bool {
    description.is_some_and(|desc| {
        desc.AttachedToDesktop.as_bool()
            && desc.ColorSpace.0 == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020.0
    })
}

/// Queries the DXGI output color description for the display containing
/// `hwnd`. Returns `None` when the window or monitor cannot be resolved;
/// callers must stay on the SDR path in that case.
fn display_output_description(hwnd: HWND) -> Option<DXGI_OUTPUT_DESC1> {
    if hwnd.0.is_null() {
        return None;
    }
    // DXGI caches output color state on the factory; create a fresh factory so
    // Windows HDR toggles and display reconfigurations are observed.
    let factory: IDXGIFactory2 = unsafe { CreateDXGIFactory1() }.ok()?;
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    if monitor.0.is_null() {
        return None;
    }
    let mut adapter_index = 0;
    while let Ok(adapter) = unsafe { factory.EnumAdapters(adapter_index) } {
        let mut output_index = 0;
        while let Ok(output) = unsafe { adapter.EnumOutputs(output_index) } {
            if unsafe { output.GetDesc() }
                .ok()
                .is_some_and(|desc| desc.Monitor.0 == monitor.0)
            {
                let output6: IDXGIOutput6 = output.cast().ok()?;
                return unsafe { output6.GetDesc1() }.ok();
            }
            output_index += 1;
        }
        adapter_index += 1;
    }
    None
}

fn configure_swapchain_color_space(
    swapchain: &IDXGISwapChain1,
    output_mode: D3d11OutputMode,
) -> Result<()> {
    let swapchain3: IDXGISwapChain3 = swapchain
        .cast()
        .map_err(|error| d3d_error("IDXGISwapChain1::cast<IDXGISwapChain3>", error))?;
    let color_space = output_mode.color_space();
    if matches!(output_mode, D3d11OutputMode::Hdr10) {
        let support = unsafe { swapchain3.CheckColorSpaceSupport(color_space) }
            .map_err(|error| d3d_error("IDXGISwapChain3::CheckColorSpaceSupport(HDR10)", error))?;
        if support & DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT.0 as u32 == 0 {
            return Err(PlayerError::Renderer(
                "d3d11: HDR10 swapchain color space is not presentable".to_string(),
            ));
        }
    }
    unsafe { swapchain3.SetColorSpace1(color_space) }
        .map_err(|error| d3d_error("IDXGISwapChain3::SetColorSpace1", error))
}

fn set_hdr10_metadata(
    swapchain: &IDXGISwapChain1,
    metadata: DXGI_HDR_METADATA_HDR10,
) -> Result<()> {
    let swapchain4: IDXGISwapChain4 = swapchain
        .cast()
        .map_err(|error| d3d_error("IDXGISwapChain1::cast<IDXGISwapChain4>", error))?;
    let bytes = unsafe {
        std::slice::from_raw_parts(
            (&metadata as *const DXGI_HDR_METADATA_HDR10).cast::<u8>(),
            mem::size_of::<DXGI_HDR_METADATA_HDR10>(),
        )
    };
    unsafe { swapchain4.SetHDRMetaData(DXGI_HDR_METADATA_TYPE_HDR10, Some(bytes)) }
        .map_err(|error| d3d_error("IDXGISwapChain4::SetHDRMetaData(HDR10)", error))
}

fn clear_hdr_metadata(swapchain: &IDXGISwapChain1) -> Result<()> {
    let swapchain4: IDXGISwapChain4 = swapchain
        .cast()
        .map_err(|error| d3d_error("IDXGISwapChain1::cast<IDXGISwapChain4>", error))?;
    unsafe { swapchain4.SetHDRMetaData(DXGI_HDR_METADATA_TYPE_NONE, None) }
        .map_err(|error| d3d_error("IDXGISwapChain4::SetHDRMetaData(None)", error))
}

fn release_backbuffer_views(context: &ID3D11DeviceContext, surface: &mut AttachedSurface) {
    // ResizeBuffers / creating a new chain requires every RTV and SRV of the
    // current back buffer to be gone, including those bound on the immediate
    // context.
    unsafe {
        context.OMSetRenderTargets(None, None);
        context.PSSetShaderResources(0, Some(&[None, None]));
    }
    surface.render_target = None;
    surface.output_texture = None;
    surface.published_texture = None;
    surface.linear_texture = None;
    surface.linear_render_target = None;
    surface.linear_shader_resource = None;
    surface.blended_textures = [None, None];
    surface.blended_has_frame = false;
}

fn create_d3d11_event_query(device: &ID3D11Device) -> Result<ID3D11Query> {
    let desc = D3D11_QUERY_DESC {
        Query: D3D11_QUERY_EVENT,
        MiscFlags: 0,
    };
    let mut query = None;
    unsafe {
        device
            .CreateQuery(&desc, Some(&mut query))
            .map_err(|error| d3d_error("ID3D11Device::CreateQuery(video retirement)", error))?;
    }
    query.ok_or_else(|| PlayerError::Renderer("d3d11: video retirement query was null".to_string()))
}

fn d3d11_event_query_complete(context: &ID3D11DeviceContext, query: &ID3D11Query) -> Result<bool> {
    let mut complete = BOOL::default();
    unsafe {
        context
            .GetData(
                query,
                Some((&mut complete as *mut BOOL).cast::<c_void>()),
                mem::size_of::<BOOL>() as u32,
                D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32,
            )
            .map_err(|error| d3d_error("ID3D11DeviceContext::GetData(video retirement)", error))?;
    }
    Ok(complete.as_bool())
}

fn wait_for_gpu(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    timeout: Duration,
) -> Result<()> {
    let query = create_d3d11_event_query(device)?;
    unsafe {
        context.End(&query);
    }
    wait_for_fence(context, &query, timeout)
}

fn wait_for_fence(
    context: &ID3D11DeviceContext,
    fence: &ID3D11Query,
    timeout: Duration,
) -> Result<()> {
    unsafe {
        context.Flush();
    }
    let started = Instant::now();
    while !d3d11_event_query_complete(context, fence)? {
        if started.elapsed() >= timeout {
            return Err(PlayerError::Renderer(
                "d3d11: compositor GPU handoff timed out; retaining the current decoder frame"
                    .into(),
            ));
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    Ok(())
}

fn create_flutter_texture_target(
    device: &ID3D11Device,
    width: u32,
    height: u32,
) -> Result<(ID3D11Texture2D, ID3D11RenderTargetView)> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width.max(1),
        Height: height.max(1),
        MipLevels: 1,
        ArraySize: 1,
        Format: SDR_SWAPCHAIN_FORMAT,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32 | D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: D3D11_RESOURCE_MISC_SHARED.0 as u32,
    };
    let mut texture = None;
    unsafe {
        device
            .CreateTexture2D(&desc, None, Some(&mut texture))
            .map_err(|error| d3d_error("ID3D11Device::CreateTexture2D(Flutter)", error))?;
    }
    let texture = texture.ok_or_else(|| {
        PlayerError::Renderer("d3d11: Flutter output texture was null".to_string())
    })?;
    let resource: ID3D11Resource = texture
        .cast()
        .map_err(|error| d3d_error("ID3D11Texture2D::cast<ID3D11Resource>(Flutter)", error))?;
    let mut render_target = None;
    unsafe {
        device
            .CreateRenderTargetView(&resource, None, Some(&mut render_target))
            .map_err(|error| d3d_error("ID3D11Device::CreateRenderTargetView(Flutter)", error))?;
    }
    Ok((
        texture,
        render_target.ok_or_else(|| {
            PlayerError::Renderer("d3d11: Flutter render target view was null".to_string())
        })?,
    ))
}

fn create_render_target(
    device: &ID3D11Device,
    swapchain: &IDXGISwapChain1,
) -> Result<ID3D11RenderTargetView> {
    trace("create_render_target: GetBuffer");
    let back_buffer: ID3D11Texture2D = unsafe { swapchain.GetBuffer(0) }
        .map_err(|error| d3d_error("IDXGISwapChain1::GetBuffer", error))?;
    trace("create_render_target: cast resource");
    let resource: ID3D11Resource = back_buffer
        .cast()
        .map_err(|error| d3d_error("ID3D11Texture2D::cast<ID3D11Resource>", error))?;
    let mut view = None;
    unsafe {
        trace("create_render_target: CreateRenderTargetView");
        device
            .CreateRenderTargetView(&resource, None, Some(&mut view))
            .map_err(|error| d3d_error("ID3D11Device::CreateRenderTargetView", error))?;
    }
    let view =
        view.ok_or_else(|| PlayerError::Renderer("d3d11: render target was null".to_string()))?;
    trace("create_render_target: done");
    Ok(view)
}

fn create_linear_render_target(
    device: &ID3D11Device,
    width: u32,
    height: u32,
) -> Result<(
    ID3D11Texture2D,
    ID3D11RenderTargetView,
    ID3D11ShaderResourceView,
)> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width.max(1),
        Height: height.max(1),
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32 | D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut texture = None;
    unsafe {
        device
            .CreateTexture2D(&desc, None, Some(&mut texture))
            .map_err(|error| d3d_error("ID3D11Device::CreateTexture2D(linear target)", error))?;
    }
    let texture = texture.ok_or_else(|| {
        PlayerError::Renderer("d3d11: linear render target texture was null".to_string())
    })?;
    let resource: ID3D11Resource = texture.cast().map_err(|error| {
        d3d_error(
            "ID3D11Texture2D::cast<ID3D11Resource>(linear target)",
            error,
        )
    })?;
    let mut render_target = None;
    let mut shader_resource = None;
    unsafe {
        device
            .CreateRenderTargetView(&resource, None, Some(&mut render_target))
            .map_err(|error| {
                d3d_error("ID3D11Device::CreateRenderTargetView(linear target)", error)
            })?;
        device
            .CreateShaderResourceView(&resource, None, Some(&mut shader_resource))
            .map_err(|error| {
                d3d_error(
                    "ID3D11Device::CreateShaderResourceView(linear target)",
                    error,
                )
            })?;
    }
    Ok((
        texture,
        render_target.ok_or_else(|| {
            PlayerError::Renderer("d3d11: linear render target view was null".to_string())
        })?,
        shader_resource.ok_or_else(|| {
            PlayerError::Renderer("d3d11: linear shader resource view was null".to_string())
        })?,
    ))
}

fn present_swapchain(swapchain: &IDXGISwapChain1, operation: &'static str) -> Result<bool> {
    let params = DXGI_PRESENT_PARAMETERS {
        DirtyRectsCount: 0,
        pDirtyRects: ptr::null_mut(),
        pScrollRect: ptr::null_mut(),
        pScrollOffset: ptr::null_mut(),
    };
    let status = unsafe { swapchain.Present1(0, DXGI_PRESENT_DO_NOT_WAIT, &params) };
    // Rendering shares the Windows platform thread with WM_MOVING. Never wait
    // for a full DXGI queue here: dropping one presentation keeps window
    // interaction responsive while decode/audio continue normally.
    if status == DXGI_ERROR_WAS_STILL_DRAWING {
        return Ok(false);
    }
    status.ok().map_err(|error| d3d_error(operation, error))?;
    Ok(status.0 == 0) // S_OK; retry occluded/status-only presentations.
}

fn create_plane_srv(
    state: &D3d11DeviceState,
    texture: &ID3D11Texture2D,
    array_index: u32,
    format: DXGI_FORMAT,
) -> Result<ID3D11ShaderResourceView> {
    let resource: ID3D11Resource = texture
        .cast()
        .map_err(|error| d3d_error("ID3D11Texture2D::cast<ID3D11Resource>", error))?;
    let desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D_SRV_DIMENSION_TEXTURE2DARRAY,
        Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2DArray: D3D11_TEX2D_ARRAY_SRV {
                MostDetailedMip: 0,
                MipLevels: 1,
                FirstArraySlice: array_index,
                ArraySize: 1,
            },
        },
    };
    let mut view = None;
    unsafe {
        state
            .device
            .CreateShaderResourceView(&resource, Some(&desc), Some(&mut view))
            .map_err(|error| {
                d3d_error(
                    "ID3D11Device::CreateShaderResourceView(D3D11VA plane)",
                    error,
                )
            })?;
    }
    view.ok_or_else(|| PlayerError::Renderer("d3d11: shader resource view was null".to_string()))
}

fn create_cpu_texture(
    state: &D3d11DeviceState,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    data: &[u8],
    bytes_per_row: u32,
) -> Result<D3d11OverlayTexture> {
    if width == 0 || height == 0 || bytes_per_row == 0 {
        return Err(PlayerError::Renderer(
            "d3d11: CPU texture dimensions must be non-zero".to_string(),
        ));
    }
    let required_len = (bytes_per_row as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| PlayerError::Renderer("d3d11: CPU texture size overflow".into()))?;
    if data.len() < required_len {
        return Err(PlayerError::Renderer(format!(
            "d3d11: CPU texture has {} bytes, expected at least {required_len}",
            data.len()
        )));
    }
    // SAFETY: this initialized slice covers the full checked CPU texture span.
    unsafe {
        create_cpu_texture_from_ptr(state, width, height, format, data.as_ptr(), bytes_per_row)
    }
}

/// The caller must keep visible source bytes readable and the full
/// `bytes_per_row * height` span allocated until CreateTexture2D returns.
/// Row padding need not be initialized; no Rust reference spans that padding.
unsafe fn create_cpu_texture_from_ptr(
    state: &D3d11DeviceState,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    data: *const u8,
    bytes_per_row: u32,
) -> Result<D3d11OverlayTexture> {
    // SAFETY: passed through the checked initialized-data span.
    unsafe {
        create_cpu_texture_with_view_from_ptr(
            state,
            (width, height),
            (format, format),
            (data, bytes_per_row),
            D3D11_BIND_SHADER_RESOURCE.0 as u32,
        )
    }
}

/// The caller must keep the initial data valid under the same contract as
/// create_cpu_texture_from_ptr and use compatible texture/view formats.
unsafe fn create_cpu_texture_with_view_from_ptr(
    state: &D3d11DeviceState,
    (width, height): (u32, u32),
    (format, srv_format): (DXGI_FORMAT, DXGI_FORMAT),
    (data, bytes_per_row): (*const u8, u32),
    bind_flags: u32,
) -> Result<D3d11OverlayTexture> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: bind_flags,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let subresource = D3D11_SUBRESOURCE_DATA {
        pSysMem: data as *const c_void,
        SysMemPitch: bytes_per_row,
        SysMemSlicePitch: bytes_per_row.saturating_mul(height),
    };
    let mut texture = None;
    unsafe {
        state
            .device
            .CreateTexture2D(&desc, Some(&subresource), Some(&mut texture))
            .map_err(|error| d3d_error("ID3D11Device::CreateTexture2D(cpu)", error))?;
    }
    let texture =
        texture.ok_or_else(|| PlayerError::Renderer("d3d11: CPU texture was null".to_string()))?;
    let view = create_texture2d_srv(state, &texture, srv_format)?;
    Ok(D3d11OverlayTexture {
        _texture: texture,
        view,
    })
}

fn create_texture2d_srv(
    state: &D3d11DeviceState,
    texture: &ID3D11Texture2D,
    format: DXGI_FORMAT,
) -> Result<ID3D11ShaderResourceView> {
    let resource: ID3D11Resource = texture
        .cast()
        .map_err(|error| d3d_error("ID3D11Texture2D::cast<ID3D11Resource>", error))?;
    let desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: ::windows::Win32::Graphics::Direct3D::D3D_SRV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D11_TEX2D_SRV {
                MostDetailedMip: 0,
                MipLevels: 1,
            },
        },
    };
    let mut view = None;
    unsafe {
        state
            .device
            .CreateShaderResourceView(&resource, Some(&desc), Some(&mut view))
            .map_err(|error| d3d_error("ID3D11Device::CreateShaderResourceView(overlay)", error))?;
    }
    view.ok_or_else(|| PlayerError::Renderer("d3d11: overlay SRV was null".to_string()))
}

fn create_input_layout(device: &ID3D11Device, vertex_blob: &ID3DBlob) -> Result<ID3D11InputLayout> {
    const POSITION: &[u8] = b"POSITION\0";
    const TEXCOORD: &[u8] = b"TEXCOORD\0";
    let elements = [
        D3D11_INPUT_ELEMENT_DESC {
            SemanticName: PCSTR(POSITION.as_ptr()),
            SemanticIndex: 0,
            Format: DXGI_FORMAT_R32G32_FLOAT,
            InputSlot: 0,
            AlignedByteOffset: 0,
            InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
            InstanceDataStepRate: 0,
        },
        D3D11_INPUT_ELEMENT_DESC {
            SemanticName: PCSTR(TEXCOORD.as_ptr()),
            SemanticIndex: 0,
            Format: DXGI_FORMAT_R32G32_FLOAT,
            InputSlot: 0,
            AlignedByteOffset: 8,
            InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
            InstanceDataStepRate: 0,
        },
    ];
    let mut layout = None;
    unsafe {
        device
            .CreateInputLayout(&elements, blob_bytes(vertex_blob), Some(&mut layout))
            .map_err(|error| d3d_error("ID3D11Device::CreateInputLayout", error))?;
    }
    layout.ok_or_else(|| PlayerError::Renderer("d3d11: input layout was null".to_string()))
}

fn create_vertex_buffer(device: &ID3D11Device) -> Result<ID3D11Buffer> {
    let vertices = video_vertices(D3d11TexRect::FULL);
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: mem::size_of_val(&vertices) as u32,
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: ::windows::Win32::Graphics::Direct3D11::D3D11_BIND_VERTEX_BUFFER.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
        StructureByteStride: 0,
    };
    let data = D3D11_SUBRESOURCE_DATA {
        pSysMem: vertices.as_ptr() as *const c_void,
        SysMemPitch: 0,
        SysMemSlicePitch: 0,
    };
    create_buffer(
        device,
        &desc,
        Some(&data),
        "ID3D11Device::CreateBuffer(vertex)",
    )
}

fn video_vertices(tex_rect: D3d11TexRect) -> [VideoVertex; 6] {
    let left = tex_rect.x;
    let right = tex_rect.right();
    let top = tex_rect.y;
    let bottom = tex_rect.bottom();
    [
        VideoVertex {
            position: [-1.0, -1.0],
            texcoord: [left, bottom],
        },
        VideoVertex {
            position: [-1.0, 1.0],
            texcoord: [left, top],
        },
        VideoVertex {
            position: [1.0, -1.0],
            texcoord: [right, bottom],
        },
        VideoVertex {
            position: [1.0, -1.0],
            texcoord: [right, bottom],
        },
        VideoVertex {
            position: [-1.0, 1.0],
            texcoord: [left, top],
        },
        VideoVertex {
            position: [1.0, 1.0],
            texcoord: [right, top],
        },
    ]
}

fn create_constants_buffer(device: &ID3D11Device) -> Result<ID3D11Buffer> {
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: mem::size_of::<D3d11VideoConstants>() as u32,
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
        StructureByteStride: 0,
    };
    create_buffer(device, &desc, None, "ID3D11Device::CreateBuffer(constants)")
}

fn create_overlay_constants_buffer(device: &ID3D11Device) -> Result<ID3D11Buffer> {
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: mem::size_of::<OverlayUniforms>() as u32,
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
        StructureByteStride: 0,
    };
    create_buffer(
        device,
        &desc,
        None,
        "ID3D11Device::CreateBuffer(overlay constants)",
    )
}

fn create_overlay_blend_state(device: &ID3D11Device) -> Result<ID3D11BlendState> {
    let target = D3D11_RENDER_TARGET_BLEND_DESC {
        BlendEnable: true.into(),
        SrcBlend: D3D11_BLEND_SRC_ALPHA,
        DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
        BlendOp: D3D11_BLEND_OP_ADD,
        SrcBlendAlpha: D3D11_BLEND_ONE,
        DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
        BlendOpAlpha: D3D11_BLEND_OP_ADD,
        RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
    };
    let mut render_targets = [D3D11_RENDER_TARGET_BLEND_DESC::default(); 8];
    render_targets[0] = target;
    let desc = D3D11_BLEND_DESC {
        AlphaToCoverageEnable: false.into(),
        IndependentBlendEnable: false.into(),
        RenderTarget: render_targets,
    };
    let mut state = None;
    unsafe {
        device
            .CreateBlendState(&desc, Some(&mut state))
            .map_err(|error| d3d_error("ID3D11Device::CreateBlendState(overlay)", error))?;
    }
    state.ok_or_else(|| PlayerError::Renderer("d3d11: overlay blend state was null".to_string()))
}

fn create_buffer(
    device: &ID3D11Device,
    desc: &D3D11_BUFFER_DESC,
    data: Option<&D3D11_SUBRESOURCE_DATA>,
    operation: &'static str,
) -> Result<ID3D11Buffer> {
    let mut buffer = None;
    unsafe {
        device
            .CreateBuffer(desc, data.map(|data| data as *const _), Some(&mut buffer))
            .map_err(|error| d3d_error(operation, error))?;
    }
    buffer.ok_or_else(|| PlayerError::Renderer(format!("d3d11: {operation} returned null")))
}

fn create_sampler(device: &ID3D11Device) -> Result<ID3D11SamplerState> {
    let desc = D3D11_SAMPLER_DESC {
        Filter: ::windows::Win32::Graphics::Direct3D11::D3D11_FILTER_MIN_MAG_MIP_LINEAR,
        AddressU: ::windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE_ADDRESS_CLAMP,
        AddressV: ::windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE_ADDRESS_CLAMP,
        AddressW: ::windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE_ADDRESS_CLAMP,
        MipLODBias: 0.0,
        MaxAnisotropy: 1,
        ComparisonFunc: ::windows::Win32::Graphics::Direct3D11::D3D11_COMPARISON_NEVER,
        BorderColor: [0.0; 4],
        MinLOD: 0.0,
        MaxLOD: f32::MAX,
    };
    let mut sampler = None;
    unsafe {
        device
            .CreateSamplerState(&desc, Some(&mut sampler))
            .map_err(|error| d3d_error("ID3D11Device::CreateSamplerState", error))?;
    }
    sampler.ok_or_else(|| PlayerError::Renderer("d3d11: sampler was null".to_string()))
}

fn compile_shader(entry: &'static str, target: &'static str) -> Result<ID3DBlob> {
    compile_shader_source(SHADER_SOURCE, entry, target)
}

fn compile_shader_source(
    source: &'static [u8],
    entry: &'static str,
    target: &'static str,
) -> Result<ID3DBlob> {
    let mut code = None;
    let mut errors = None;
    let entry = nul(entry);
    let target = nul(target);
    unsafe {
        let result = D3DCompile(
            source.as_ptr() as *const c_void,
            source.len(),
            PCSTR::null(),
            None,
            None,
            PCSTR(entry.as_ptr()),
            PCSTR(target.as_ptr()),
            0,
            0,
            &mut code,
            Some(&mut errors),
        );
        if let Err(error) = result {
            let message = errors
                .as_ref()
                .map(blob_to_string)
                .unwrap_or_else(|| error.message());
            return Err(PlayerError::Renderer(format!(
                "d3d11: D3DCompile({}/{}) failed: {message}",
                String::from_utf8_lossy(&entry[..entry.len() - 1]),
                String::from_utf8_lossy(&target[..target.len() - 1])
            )));
        }
    }
    code.ok_or_else(|| PlayerError::Renderer("d3d11: D3DCompile returned null".to_string()))
}

fn clone_d3d11_texture(raw: *mut c_void) -> Result<ID3D11Texture2D> {
    if raw.is_null() {
        return Err(PlayerError::Renderer(
            "d3d11: D3D11VA texture pointer is null".to_string(),
        ));
    }
    let borrowed = unsafe { ID3D11Texture2D::from_raw_borrowed(&raw) }.ok_or_else(|| {
        PlayerError::Renderer("d3d11: failed to borrow D3D11VA texture".to_string())
    })?;
    Ok(borrowed.clone())
}

fn source_color_for_frame(frame: &PlayerVideoFrame) -> SourceColorState {
    SourceColorState::new(
        frame.frame.color_primaries(),
        frame.frame.transfer_function(),
    )
    .range(frame.frame.color_range())
    .matrix(frame.frame.matrix_coefficients())
    .hdr_metadata(frame.frame.hdr_metadata())
    .dovi(frame.frame.dovi_metadata())
    .measured_scene_avg_nits(frame.scene_avg_nits)
}

fn constants_for_frame(
    source: SourceColorState,
    texture_format: D3d11VideoTextureFormat,
    target: TargetColorState,
) -> VideoUniforms {
    let pipeline = VideoRenderPipeline::new(source, target);
    let uniforms = VideoUniforms::from_pipeline(
        &pipeline,
        matches!(texture_format, D3d11VideoTextureFormat::P010),
        false,
    );
    if matches!(target.transfer, TransferFunction::Pq) {
        uniforms.scene_linear_output()
    } else {
        uniforms
    }
}

fn dxgi_hdr10_metadata(source: SourceColorState) -> DXGI_HDR_METADATA_HDR10 {
    let mastering = source
        .hdr_metadata
        .and_then(|metadata| metadata.mastering_display);
    let content_light = source
        .hdr_metadata
        .and_then(|metadata| metadata.content_light);
    let default_primaries = primaries_coordinates(ColorPrimaries::Bt2020);
    let primaries = mastering
        .and_then(|metadata| metadata.display_primaries)
        .map(|primaries| PrimariesCoordinates {
            red: primaries[0],
            green: primaries[1],
            blue: primaries[2],
            white: mastering
                .and_then(|metadata| metadata.white_point)
                .unwrap_or(default_primaries.white),
        })
        .unwrap_or(default_primaries);
    let max_mastering = mastering
        .and_then(|metadata| metadata.max_luminance_nits)
        .unwrap_or(source.nominal_peak_nits.max(1000.0));
    let min_mastering = mastering
        .and_then(|metadata| metadata.min_luminance_nits)
        .unwrap_or(0.005);
    let max_cll = content_light
        .map(|metadata| metadata.max_content_light_level_nits)
        .unwrap_or_else(|| max_mastering.round().max(1.0) as u32);
    let max_fall = content_light
        .map(|metadata| metadata.max_frame_average_light_level_nits)
        .unwrap_or_else(|| (max_mastering * 0.4).round().max(1.0) as u32);

    DXGI_HDR_METADATA_HDR10 {
        RedPrimary: dxgi_chromaticity(primaries.red),
        GreenPrimary: dxgi_chromaticity(primaries.green),
        BluePrimary: dxgi_chromaticity(primaries.blue),
        WhitePoint: dxgi_chromaticity(primaries.white),
        MaxMasteringLuminance: nits_u32(max_mastering),
        MinMasteringLuminance: min_mastering_luminance(min_mastering),
        MaxContentLightLevel: clamp_u16(max_cll),
        MaxFrameAverageLightLevel: clamp_u16(max_fall),
    }
}

fn dxgi_chromaticity(value: Chromaticity) -> [u16; 2] {
    [chromaticity_coord(value.x), chromaticity_coord(value.y)]
}

fn chromaticity_coord(value: f32) -> u16 {
    if value.is_finite() {
        (value.clamp(0.0, 1.0) * 50_000.0)
            .round()
            .clamp(0.0, u16::MAX as f32) as u16
    } else {
        0
    }
}

fn nits_u32(value: f32) -> u32 {
    if value.is_finite() {
        value.round().clamp(1.0, u32::MAX as f32) as u32
    } else {
        1000
    }
}

fn min_mastering_luminance(value: f32) -> u32 {
    if value.is_finite() {
        (value.max(0.0) * 10_000.0)
            .round()
            .clamp(0.0, u32::MAX as f32) as u32
    } else {
        50
    }
}

fn clamp_u16(value: u32) -> u16 {
    value.min(u16::MAX as u32) as u16
}

fn nul(value: &str) -> Vec<u8> {
    let mut bytes = value.as_bytes().to_vec();
    bytes.push(0);
    bytes
}

fn blob_bytes(blob: &ID3DBlob) -> &[u8] {
    unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize())
    }
}

fn blob_to_string(blob: &ID3DBlob) -> String {
    String::from_utf8_lossy(blob_bytes(blob)).into_owned()
}

fn trace(message: &str) {
    if std::env::var_os("ERIKA_D3D11_TRACE").is_some() {
        eprintln!("erika d3d11: {message}");
    }
}

fn report_upscaler_failure(stage: &str, mode: LumaUpscalerMode, error: &PlayerError) {
    crate::trace::diagnostic_at(
        crate::trace::LogLevel::Warn,
        format!(
            "Erika D3D11 upscaler {} disabled after {stage} failure: {error}",
            mode.label()
        ),
    );
    crate::trace::diagnostic(
        serde_json::json!({
            "event": "luma_upscaler",
            "stage": stage,
            "renderer": "d3d11",
            "requestedMode": mode.label(),
            "activeBackend": "inactive",
            "reason": error.to_string(),
            "fallback": "native_luma_sampling",
        })
        .to_string(),
    );
}

fn d3d11va_srv_error(
    error: PlayerError,
    desc: &D3D11_TEXTURE2D_DESC,
    array_index: u32,
) -> PlayerError {
    PlayerError::Renderer(format!(
        "{error}; texture desc format={:?} bind_flags=0x{:x} misc_flags=0x{:x} usage={:?} array_size={} mip_levels={} sample_count={} array_index={}",
        desc.Format,
        desc.BindFlags,
        desc.MiscFlags,
        desc.Usage,
        desc.ArraySize,
        desc.MipLevels,
        desc.SampleDesc.Count,
        array_index
    ))
}

fn d3d_error(operation: &'static str, error: ::windows::core::Error) -> PlayerError {
    PlayerError::Renderer(format!("d3d11: {operation} failed: {}", error.message()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::danmaku::DanmakuGlyphInstance;

    fn software_test_renderer() -> D3d11Renderer {
        gpu_test_renderer(
            ::windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP,
            D3D_FEATURE_LEVEL_11_0,
        )
    }

    pub(super) fn gpu_test_renderer(
        driver: ::windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE,
        feature_level: D3D_FEATURE_LEVEL,
    ) -> D3d11Renderer {
        let mut device = None;
        let mut context = None;
        unsafe {
            D3D11CreateDevice(
                None,
                driver,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[feature_level]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .expect("create GPU test device");
        }
        // These tests check rendered pixels and device recovery, not real-time
        // latency. Software rendering on a busy CI runner can exceed the
        // production 100 ms handoff budget, especially on the first frame.
        let mut renderer = D3d11Renderer::with_config(MetalRendererConfig {
            compositor_handoff_timeout: Duration::from_secs(10),
            ..MetalRendererConfig::default()
        })
        .unwrap();
        renderer
            .set_device(device.unwrap(), context.unwrap())
            .unwrap();
        renderer
    }

    #[test]
    fn tone_map_cache_restores_video_before_overlay_and_preserves_scene_skip() {
        let mut renderer = software_test_renderer();
        renderer
            .attach_surface(PlatformSurface::FlutterTexture(
                crate::core::FlutterTextureHandle::new(
                    FlutterTextureKind::WindowsTextureRegistrar,
                    1,
                    4,
                    4,
                    1.0,
                ),
            ))
            .unwrap();
        let upload = |renderer: &mut D3d11Renderer, luma| {
            renderer
                .upload_planar_frame(
                    &PlanarFrame {
                        format: PlanarPixelFormat::Nv12,
                        width: 4,
                        height: 4,
                        luma: vec![luma; 16],
                        chroma: vec![128; 8],
                    },
                    SourceColorState::new(ColorPrimaries::Bt709, TransferFunction::Pq),
                )
                .unwrap();
        };
        let overlay = OverlayFrame {
            pts: Duration::ZERO,
            viewport: crate::overlay::OverlayViewport::new(4, 4),
            subtitle_planes: vec![crate::subtitle::SubtitleBitmapPlane::new(
                0,
                0,
                4,
                4,
                [255, 0, 0, 255].repeat(16),
            )],
            subtitle_alpha_planes: vec![],
            subtitle_changed: true,
        };
        let draw = |renderer: &mut D3d11Renderer, overlay: Option<&OverlayFrame>| {
            let context = RenderFrameContext::new(Duration::ZERO, 1).overlay(overlay);
            assert!(renderer.render_current_frame(context).unwrap());
            read_bgra_pixel(
                renderer.state.as_ref().unwrap(),
                renderer
                    .surface
                    .as_ref()
                    .unwrap()
                    .published_texture
                    .as_ref()
                    .unwrap(),
            )
        };
        upload(&mut renderer, 16);
        assert_eq!(draw(&mut renderer, Some(&overlay)), [0, 0, 255, 255]);
        let clean = draw(&mut renderer, None);
        assert_eq!(clean, [0, 0, 0, 255]);
        assert_eq!(draw(&mut renderer, None), clean);
        assert_eq!(renderer.stats.tonemap_passes, 1);
        assert_eq!(renderer.stats.tonemap_cache_hits, 1);
        upload(&mut renderer, 200);
        assert_ne!(draw(&mut renderer, None), clean);
        assert_eq!(renderer.stats.tonemap_passes, 2);
        renderer.clear_current_frame().unwrap();
        assert_eq!(renderer.tone_map_cache.allocated_bytes(), 0);
    }

    #[test]
    fn software_device_invalidation_rebuilds_flutter_targets_and_preserves_pixels() {
        use crate::core::FlutterTextureHandle;
        let mut renderer = software_test_renderer();
        renderer
            .attach_surface(PlatformSurface::FlutterTexture(FlutterTextureHandle::new(
                FlutterTextureKind::WindowsTextureRegistrar,
                1,
                4,
                4,
                1.0,
            )))
            .unwrap();
        let upload = |renderer: &mut D3d11Renderer| {
            renderer
                .upload_planar_frame(
                    &PlanarFrame {
                        format: PlanarPixelFormat::Nv12,
                        width: 4,
                        height: 4,
                        luma: vec![235; 16],
                        chroma: vec![128; 8],
                    },
                    SourceColorState::new(ColorPrimaries::Bt709, TransferFunction::Bt1886),
                )
                .unwrap();
            assert!(
                renderer
                    .render_current_frame(RenderFrameContext::new(Duration::ZERO, 1))
                    .unwrap()
            );
        };
        upload(&mut renderer);
        let old_device = renderer.state.as_ref().unwrap().device.clone();
        let old_image = renderer
            .surface
            .as_ref()
            .unwrap()
            .published_texture
            .as_ref()
            .unwrap()
            .clone();
        let before = read_bgra_pixel(renderer.state.as_ref().unwrap(), &old_image);
        assert_eq!(before, [255, 255, 255, 255]);

        // Exercise the native teardown/rebuild that a removal HRESULT selects,
        // without resetting the user's GPU or disrupting other applications.
        renderer.invalidate_device();
        upload(&mut renderer);
        let state = renderer.state.as_ref().unwrap();
        let image = renderer
            .surface
            .as_ref()
            .unwrap()
            .published_texture
            .as_ref()
            .unwrap();
        assert_ne!(state.device.as_raw(), old_device.as_raw());
        assert_ne!(image.as_raw(), old_image.as_raw());
        assert_eq!(
            unsafe { image.GetDevice() }.unwrap().as_raw(),
            state.device.as_raw()
        );
        assert_eq!(read_bgra_pixel(state, image), before);
    }

    #[test]
    fn software_p010_upload_preserves_odd_dimensions_and_sample_precision() {
        use ::windows::Win32::Graphics::Direct3D11::{
            D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_USAGE_STAGING,
        };
        let mut renderer = software_test_renderer();
        let luma: Vec<u8> = [64u16, 128, 256, 512, 1000, 1023, 940, 128, 64]
            .into_iter()
            .flat_map(|value| (value << 6).to_le_bytes())
            .collect();
        let chroma: Vec<u8> = [64u16, 960, 128, 896, 512, 512, 960, 64]
            .into_iter()
            .flat_map(|value| (value << 6).to_le_bytes())
            .collect();
        renderer
            .upload_planar_frame(
                &PlanarFrame {
                    format: PlanarPixelFormat::P010,
                    width: 3,
                    height: 3,
                    luma: luma.clone(),
                    chroma: chroma.clone(),
                },
                SourceColorState::new(ColorPrimaries::Bt2020, TransferFunction::Pq),
            )
            .unwrap();
        let video = renderer.current_video.as_ref().unwrap();
        assert_eq!(video.constants.is_p010, 1);
        assert_eq!(video.tex_rect, D3d11TexRect::FULL);
        let state = renderer.state.as_ref().unwrap();
        for (view, width, height, format, expected, pitch) in [
            (&video.luma, 3, 3, DXGI_FORMAT_R16_UNORM, luma, 6usize),
            (
                &video.chroma,
                2,
                2,
                DXGI_FORMAT_R16G16_UNORM,
                chroma,
                8usize,
            ),
        ] {
            unsafe {
                let texture: ID3D11Texture2D = view.GetResource().unwrap().cast().unwrap();
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                texture.GetDesc(&mut desc);
                assert_eq!(
                    (desc.Width, desc.Height, desc.Format),
                    (width, height, format)
                );
                desc.Usage = D3D11_USAGE_STAGING;
                desc.BindFlags = 0;
                desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                let mut staging = None;
                state
                    .device
                    .CreateTexture2D(&desc, None, Some(&mut staging))
                    .unwrap();
                let staging = staging.unwrap();
                state.context.CopyResource(&staging, &texture);
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                state
                    .context
                    .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                    .unwrap();
                let mut actual = Vec::new();
                for row in 0..height as usize {
                    actual.extend_from_slice(std::slice::from_raw_parts(
                        mapped
                            .pData
                            .cast::<u8>()
                            .add(row * mapped.RowPitch as usize),
                        pitch,
                    ));
                }
                state.context.Unmap(&staging, 0);
                assert_eq!(actual, expected);
            }
        }
        assert_eq!(renderer.runtime_stats().software_video_frames, 1);
        assert_eq!(renderer.runtime_stats().hdr_source_frames, 1);
    }

    #[test]
    fn hevc_422_uses_native_p010_textures() {
        let mut renderer = software_test_renderer();
        for frame in Frame::test_hevc_422() {
            renderer
                .upload_player_frame(&PlayerVideoFrame {
                    frame: crate::renderer::VideoFramePayload::from_decoded(frame).unwrap(),
                    decode_backend: crate::ffmpeg::DecoderBackend::Software,
                    pts: None,
                    media_time: Duration::ZERO,
                    late_by: None,
                    generation: 1,
                    scene_avg_nits: None,
                })
                .unwrap();
            let video = renderer.current_video.as_ref().unwrap();
            assert_eq!(video.constants.is_p010, 1);
            assert_eq!((video.width, video.height), (64, 48));
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { video._texture.GetDesc(&mut desc) };
            assert_eq!(desc.Format, DXGI_FORMAT_R16_UNORM);
            assert!(renderer.software_scaler.buffer_bytes() >= 64 * 48 * 3);
        }
        renderer.clear_current_frame().unwrap();
        assert_eq!(renderer.software_scaler.buffer_bytes(), 0);
    }

    #[test]
    fn software_wmv_uploads_to_native_d3d11() {
        use crate::ffmpeg::{DecoderBackend, DecoderOutputFrame, Demuxer, StreamSelection};
        use crate::renderer::VideoFramePayload;
        let mut renderer = software_test_renderer();
        let path = crate::test_manifest_dir().join("testdata/software/wmv2-wmav2.asf");
        let mut demuxer = Demuxer::open_path(path).unwrap();
        demuxer
            .set_stream_selection(StreamSelection::only([0]))
            .unwrap();
        let mut decoder = demuxer.open_decoder(0).unwrap();
        let mut uploads = 0;
        while let Some(packet) = demuxer.read_packet().unwrap() {
            decoder.send_packet(&packet).unwrap();
            while let DecoderOutputFrame::Frame(frame) = decoder.receive_frame().unwrap() {
                let player_frame = PlayerVideoFrame {
                    frame: VideoFramePayload::from_decoded(frame).unwrap(),
                    decode_backend: DecoderBackend::Software,
                    pts: None,
                    media_time: Duration::ZERO,
                    late_by: None,
                    generation: 0,
                    scene_avg_nits: None,
                };
                renderer.upload_player_frame(&player_frame).unwrap();
                let video = renderer.current_video.as_ref().unwrap();
                assert_eq!((video.width, video.height), (160, 90));
                assert_eq!(video.constants.is_p010, 0);
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                unsafe { video._texture.GetDesc(&mut desc) };
                assert_eq!(desc.Format, DXGI_FORMAT_R8_UNORM);
                assert_eq!((desc.Width, desc.Height), (160, 90));
                uploads += 1;
            }
        }
        assert_eq!(uploads, 20);
        assert_eq!(renderer.runtime_stats().software_video_frames, uploads);
        assert_eq!(renderer.runtime_stats().hardware_video_frames, 0);
        assert_eq!(renderer.runtime_stats().zero_copy_video_frames, 0);
        renderer.clear_current_frame().unwrap();
        assert!(renderer.current_video.is_none());
    }

    #[test]
    fn presented_scene_ignores_clock_ticks_but_detects_output_changes() {
        use crate::overlay::OverlayViewport;
        use crate::subtitle::SubtitleBitmapPlane;
        let mut overlay = OverlayFrame {
            pts: Duration::ZERO,
            viewport: OverlayViewport::new(8, 8),
            subtitle_planes: vec![SubtitleBitmapPlane::new(0, 0, 1, 1, vec![255; 4])],
            subtitle_alpha_planes: vec![],
            subtitle_changed: true,
        };
        let scene = PresentedScene::new(
            7,
            LumaUpscalerMode::Off,
            0,
            RenderFrameContext::new(Duration::ZERO, 1).overlay(Some(&overlay)),
            None,
        );
        overlay.pts = Duration::from_secs(2);
        overlay.subtitle_changed = false;
        let context = RenderFrameContext::new(Duration::from_secs(2), 1).overlay(Some(&overlay));
        assert!(scene.matches(7, LumaUpscalerMode::Off, 0, context));
        assert!(!scene.matches(8, LumaUpscalerMode::Off, 0, context));
        assert!(!scene.matches(7, LumaUpscalerMode::Off, 1, context));
        assert!(!scene.matches(7, LumaUpscalerMode::ArtCnnC4F16, 0, context));
        assert!(!scene.matches(
            7,
            LumaUpscalerMode::Off,
            0,
            RenderFrameContext::new(Duration::ZERO, 2).overlay(Some(&overlay))
        ));
        overlay.subtitle_planes[0].rgba[0] = 0; // Includes HUD pixel changes.
        assert!(!scene.matches(
            7,
            LumaUpscalerMode::Off,
            0,
            RenderFrameContext::new(Duration::ZERO, 1).overlay(Some(&overlay))
        ));
        assert!(!scene.matches(
            7,
            LumaUpscalerMode::Off,
            0,
            RenderFrameContext::new(Duration::ZERO, 1)
        ));
    }

    #[test]
    fn presented_scene_reuses_unchanged_cpu_buffers_across_video_frames() {
        use crate::danmaku::DanmakuViewport;
        use crate::overlay::OverlayViewport;
        use crate::subtitle::{SubtitleAlphaBitmap, SubtitleBitmapPlacement, SubtitleBitmapPlane};
        let mut overlay = OverlayFrame {
            pts: Duration::ZERO,
            viewport: OverlayViewport::new(128, 64),
            subtitle_planes: vec![SubtitleBitmapPlane::new(
                0,
                0,
                128,
                64,
                vec![255; 128 * 64 * 4],
            )],
            subtitle_alpha_planes: vec![SubtitleAlphaBitmap::new(
                SubtitleBitmapPlacement::new(0, 0, 128, 64),
                128,
                0xffffffff,
                vec![255; 128 * 64],
            )],
            subtitle_changed: true,
        };
        let mut plan = DanmakuRenderPlan::empty(Duration::ZERO, 1, DanmakuViewport::new(128, 64));
        plan.items.push(DanmakuGlyphInstance {
            item_id: 1,
            rect: [0.0, 0.0, 1.0, 1.0],
            tex_rect: [0.0, 0.0, 1.0, 1.0],
            color_rgba: [1.0; 4],
            outline_rgba: [0.0; 4],
            shadow_rgba: [0.0; 4],
            shadow_offset: [0.0; 2],
        });
        let mut scene = PresentedScene::new(
            1,
            LumaUpscalerMode::Off,
            0,
            RenderFrameContext::new(Duration::ZERO, 1)
                .overlay(Some(&overlay))
                .danmaku(Some(&plan)),
            None,
        );
        let rgba = scene.overlay.as_ref().unwrap().subtitle_planes[0]
            .rgba
            .as_ptr();
        let alpha = scene.overlay.as_ref().unwrap().alpha.alpha(0).as_ptr();
        let items = scene.danmaku.as_ref().unwrap().items.as_ptr();
        for token in 2..=121 {
            overlay.pts = Duration::from_millis(token * 10);
            overlay.subtitle_changed = false;
            plan.media_time = overlay.pts;
            let context = RenderFrameContext::new(overlay.pts, 1)
                .overlay(Some(&overlay))
                .danmaku(Some(&plan));
            assert!(!scene.matches(token, LumaUpscalerMode::Off, 0, context));
            scene.update(token, LumaUpscalerMode::Off, 0, context, None);
            assert!(scene.matches(token, LumaUpscalerMode::Off, 0, context));
            assert_eq!(
                scene.overlay.as_ref().unwrap().subtitle_planes[0]
                    .rgba
                    .as_ptr(),
                rgba
            );
            assert_eq!(
                scene.overlay.as_ref().unwrap().alpha.alpha(0).as_ptr(),
                alpha
            );
            assert_eq!(scene.danmaku.as_ref().unwrap().items.as_ptr(), items);
        }

        // A real subtitle/HUD change still replaces the cached pixels even
        // when the video frame is paused and subtitle_changed is false.
        overlay.subtitle_planes[0].rgba[0] = 17;
        overlay.subtitle_alpha_planes[0].alpha[0] = 23;
        let context = RenderFrameContext::new(overlay.pts, 1)
            .overlay(Some(&overlay))
            .danmaku(Some(&plan));
        assert!(!scene.matches(121, LumaUpscalerMode::Off, 0, context));
        scene.update(121, LumaUpscalerMode::Off, 0, context, None);
        assert!(scene.matches(121, LumaUpscalerMode::Off, 0, context));
        assert_eq!(
            scene.overlay.as_ref().unwrap().subtitle_planes[0].rgba[0],
            17
        );
        assert_eq!(scene.overlay.as_ref().unwrap().alpha.alpha(0)[0], 23);
        assert_eq!(scene.danmaku.as_ref().unwrap().items.as_ptr(), items);

        let rgba = scene.overlay.as_ref().unwrap().subtitle_planes[0]
            .rgba
            .as_ptr();
        plan.items[0].rect[0] = 2.0;
        let context = RenderFrameContext::new(overlay.pts, 1)
            .overlay(Some(&overlay))
            .danmaku(Some(&plan));
        assert!(!scene.matches(121, LumaUpscalerMode::Off, 0, context));
        scene.update(121, LumaUpscalerMode::Off, 0, context, None);
        assert!(scene.matches(121, LumaUpscalerMode::Off, 0, context));
        assert_eq!(
            scene.overlay.as_ref().unwrap().subtitle_planes[0]
                .rgba
                .as_ptr(),
            rgba
        );
        assert_eq!(scene.danmaku.as_ref().unwrap().items[0].rect[0], 2.0);

        scene.update(
            121,
            LumaUpscalerMode::Off,
            0,
            RenderFrameContext::new(Duration::ZERO, 2),
            None,
        );
        assert!(scene.overlay.is_none() && scene.danmaku.is_none());
        assert!(scene.matches(
            121,
            LumaUpscalerMode::Off,
            0,
            RenderFrameContext::new(Duration::ZERO, 2)
        ));
    }

    #[test]
    fn flutter_publication_is_sdr_immutable_and_stable_while_idle() {
        use crate::core::FlutterTextureHandle;
        let mut renderer = D3d11Renderer::new().unwrap();
        // WARP keeps this GPU/API contract test runnable on headless CI too.
        let mut device = None;
        let mut device_context = None;
        unsafe {
            D3D11CreateDevice(
                None,
                ::windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut device_context),
            )
            .unwrap();
        }
        renderer
            .set_device(device.unwrap(), device_context.unwrap())
            .unwrap();
        renderer
            .attach_surface(PlatformSurface::FlutterTexture(FlutterTextureHandle::new(
                FlutterTextureKind::WindowsTextureRegistrar,
                1,
                4,
                4,
                1.0,
            )))
            .unwrap();
        let first = renderer
            .surface
            .as_ref()
            .unwrap()
            .published_texture
            .as_ref()
            .unwrap()
            .clone();
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe {
            first.GetDesc(&mut desc);
        }
        assert_eq!(desc.Format, SDR_SWAPCHAIN_FORMAT);
        let source = SourceColorState::new(ColorPrimaries::Bt2020, TransferFunction::Pq);
        assert!(matches!(
            renderer.select_output_mode_for_source(source).unwrap(),
            D3d11OutputMode::Sdr
        ));
        assert_eq!(renderer.stats.hdr10_metadata_failures, 0);
        renderer.render_clear(1.0).unwrap();
        assert_eq!(
            first.as_raw(),
            renderer
                .surface
                .as_ref()
                .unwrap()
                .published_texture
                .as_ref()
                .unwrap()
                .as_raw()
        );

        let state = renderer.state.as_ref().unwrap();
        unsafe {
            state.context.ClearRenderTargetView(
                renderer
                    .surface
                    .as_ref()
                    .unwrap()
                    .render_target
                    .as_ref()
                    .unwrap(),
                &[1.0, 0.0, 0.0, 1.0],
            );
        }
        renderer.publish_flutter_texture().unwrap();
        let next = renderer
            .surface
            .as_ref()
            .unwrap()
            .published_texture
            .as_ref()
            .unwrap()
            .clone();
        assert_ne!(first.as_raw(), next.as_raw());
        assert_eq!(
            read_bgra_pixel(renderer.state.as_ref().unwrap(), &first),
            [0, 0, 0, 255]
        );
        assert_eq!(
            read_bgra_pixel(renderer.state.as_ref().unwrap(), &next),
            [0, 0, 255, 255]
        );
        renderer
            .resize_surface(SurfaceMetrics::new(8, 6, 1.0))
            .unwrap();
        unsafe {
            first.GetDesc(&mut desc);
        }
        assert_eq!((desc.Width, desc.Height), (4, 4));
        let mut resized = D3D11_TEXTURE2D_DESC::default();
        unsafe {
            renderer
                .surface
                .as_ref()
                .unwrap()
                .published_texture
                .as_ref()
                .unwrap()
                .GetDesc(&mut resized);
        }
        assert_eq!((resized.Width, resized.Height), (8, 6));
    }

    fn read_bgra_pixel(state: &D3d11DeviceState, texture: &ID3D11Texture2D) -> [u8; 4] {
        read_bgra_pixels(state, texture)[0]
    }

    pub(super) fn read_bgra_pixels(
        state: &D3d11DeviceState,
        texture: &ID3D11Texture2D,
    ) -> Vec<[u8; 4]> {
        read_texture_rows(state, texture, 4)
            .chunks_exact(4)
            .map(|pixel| pixel.try_into().unwrap())
            .collect()
    }

    pub(super) fn read_texture_rows(
        state: &D3d11DeviceState,
        texture: &ID3D11Texture2D,
        bytes_per_pixel: usize,
    ) -> Vec<u8> {
        use ::windows::Win32::Graphics::Direct3D11::{
            D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_USAGE_STAGING,
        };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe {
            texture.GetDesc(&mut desc);
        }
        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = 0;
        desc.MiscFlags = 0;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        let mut staging = None;
        unsafe {
            state
                .device
                .CreateTexture2D(&desc, None, Some(&mut staging))
                .unwrap();
        }
        let staging = staging.unwrap();
        unsafe {
            state.context.CopyResource(&staging, texture);
        }
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            state
                .context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .unwrap();
            let row_bytes = desc.Width as usize * bytes_per_pixel;
            let mut pixels = Vec::with_capacity(row_bytes * desc.Height as usize);
            for row in 0..desc.Height as usize {
                let bytes = std::slice::from_raw_parts(
                    mapped
                        .pData
                        .cast::<u8>()
                        .add(row * mapped.RowPitch as usize),
                    row_bytes,
                );
                pixels.extend_from_slice(bytes);
            }
            state.context.Unmap(&staging, 0);
            pixels
        }
    }

    #[test]
    fn presented_scene_detects_danmaku_motion_and_visibility_changes() {
        use crate::danmaku::DanmakuViewport;
        let mut plan = DanmakuRenderPlan::empty(Duration::ZERO, 1, DanmakuViewport::new(8, 8));
        plan.items.push(DanmakuGlyphInstance {
            item_id: 1,
            rect: [0.0, 0.0, 1.0, 1.0],
            tex_rect: [0.0, 0.0, 1.0, 1.0],
            color_rgba: [1.0; 4],
            outline_rgba: [0.0; 4],
            shadow_rgba: [0.0; 4],
            shadow_offset: [0.0; 2],
        });
        let scene = PresentedScene::new(
            1,
            LumaUpscalerMode::Off,
            0,
            RenderFrameContext::new(Duration::ZERO, 1).danmaku(Some(&plan)),
            None,
        );
        plan.media_time = Duration::from_secs(1);
        assert!(scene.matches(
            1,
            LumaUpscalerMode::Off,
            0,
            RenderFrameContext::new(Duration::ZERO, 1).danmaku(Some(&plan))
        ));
        plan.items[0].rect[0] = 2.0;
        assert!(!scene.matches(
            1,
            LumaUpscalerMode::Off,
            0,
            RenderFrameContext::new(Duration::ZERO, 1).danmaku(Some(&plan))
        ));
        plan.items.clear();
        assert!(!scene.matches(
            1,
            LumaUpscalerMode::Off,
            0,
            RenderFrameContext::new(Duration::ZERO, 1).danmaku(Some(&plan))
        ));
    }

    fn assert_close(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 0.0001,
            "expected {actual} to be close to {expected}"
        );
    }

    #[test]
    fn video_texture_format_maps_plane_srv_formats() {
        assert_eq!(
            D3d11VideoTextureFormat::from_dxgi(DXGI_FORMAT_NV12)
                .unwrap()
                .luma_srv(),
            DXGI_FORMAT_R8_UNORM
        );
        assert_eq!(
            D3d11VideoTextureFormat::from_dxgi(DXGI_FORMAT_P010)
                .unwrap()
                .chroma_srv(),
            DXGI_FORMAT_R16G16_UNORM
        );
    }

    #[test]
    fn d3d11_tex_rect_crops_padded_decoder_texture() {
        let rect = D3d11TexRect::visible_region(1920, 1080, 2048, 1088);

        assert_close(rect.width, 1920.0 / 2048.0);
        assert_close(rect.height, 1080.0 / 1088.0);
        let vertices = video_vertices(rect);
        assert_close(vertices[0].texcoord[1], 1080.0 / 1088.0);
        assert_close(vertices[2].texcoord[0], 1920.0 / 2048.0);
    }

    #[test]
    fn d3d11_surface_extent_is_already_physical() {
        let metrics = SurfaceMetrics::new(960, 540, 1.5);

        assert_eq!(metrics.physical_size(), (960, 540));
        assert_eq!(metrics.content_scale, 1.5);
    }

    #[test]
    fn d3d11_renderer_config_initializes_upscaler_mode() {
        let renderer = D3d11Renderer::with_config(MetalRendererConfig {
            output_mode: crate::renderer::metal::MetalOutputMode::Sdr,
            luma_upscaler: LumaUpscalerMode::ArtCnnC4F16,
            video_alpha_mode: VideoAlphaMode::Opaque,
            ..MetalRendererConfig::default()
        })
        .unwrap();

        let stats = renderer.runtime_stats();
        assert_eq!(stats.upscaler_mode, LumaUpscalerMode::ArtCnnC4F16);
        assert_eq!(stats.upscaler_backend, LumaUpscalerBackendStatus::Building);
    }

    #[test]
    fn d3d11_video_shader_compiles() {
        compile_shader("vs_main", "vs_4_0").unwrap();
        compile_shader("ps_main", "ps_4_0").unwrap();
        compile_shader("encode_ps_main", "ps_4_0").unwrap();
    }

    #[test]
    fn d3d11_overlay_shader_compiles() {
        compile_shader_source(OVERLAY_SHADER_SOURCE, "overlay_vs_main", "vs_4_0").unwrap();
        compile_shader_source(OVERLAY_SHADER_SOURCE, "overlay_ps_main", "ps_4_0").unwrap();
    }

    #[test]
    fn renderer_stats_distinguish_direct_and_shared_zero_copy() {
        let mut renderer = D3d11Renderer::new().unwrap();
        renderer.stats.hardware_video_frames = 3;
        renderer.stats.zero_copy_video_frames = 3;
        renderer.stats.direct_zero_copy_video_frames = 1;
        renderer.stats.shared_handle_video_frames = 2;
        renderer.stats.hdr_source_frames = 3;
        renderer.stats.hdr10_output_frames = 2;
        renderer.stats.sdr_tonemap_frames = 1;
        renderer.stats.hdr10_output_active = true;

        let stats = renderer.runtime_stats();
        assert_eq!(stats.hardware_video_frames, 3);
        assert_eq!(stats.zero_copy_video_frames, 3);
        assert_eq!(stats.direct_zero_copy_video_frames, 1);
        assert_eq!(stats.shared_handle_video_frames, 2);
        assert_eq!(stats.hdr_source_frames, 3);
        assert_eq!(stats.hdr10_output_frames, 2);
        assert_eq!(stats.sdr_tonemap_frames, 1);
        assert!(stats.hdr10_output_active);
    }

    #[test]
    fn hdr10_output_mode_targets_bt2020_pq() {
        let source = SourceColorState::new(ColorPrimaries::DisplayP3, TransferFunction::Pq);
        let target = D3d11OutputMode::Hdr10.target_color_for_source(source);

        assert_eq!(target.primaries, ColorPrimaries::Bt2020);
        assert_eq!(target.transfer, TransferFunction::Pq);
        assert_eq!(target.peak_nits, 10_000.0);
        assert_eq!(target.reference_white_nits, 203.0);
    }

    #[test]
    fn hdr10_video_constants_request_scene_linear_output() {
        let source = SourceColorState::new(ColorPrimaries::Bt2020, TransferFunction::Pq);
        let hdr10 = constants_for_frame(
            source,
            D3d11VideoTextureFormat::P010,
            D3d11OutputMode::Hdr10.target_color(),
        );
        let sdr = constants_for_frame(
            source,
            D3d11VideoTextureFormat::P010,
            D3d11OutputMode::Sdr.target_color(),
        );

        assert_eq!(hdr10.scene_linear, 1);
        assert_eq!(sdr.scene_linear, 0);
    }

    #[test]
    fn hlsl_evaluates_reinhard_and_mobius_in_linear_nits() {
        // libplacebo runs these two curves in the linear PL_HDR_NORM domain
        // and only the PQ-domain operators work on encoded values; evaluating
        // them on PQ codes moved the Mobius knee far below its intended
        // position. The HLSL is compiled by the D3D11 runtime, not by the Rust
        // build, so this pins the source shape rather than executing it.
        let source = std::str::from_utf8(SHADER_SOURCE).unwrap();
        for branch in ["if (tone_map == 1u)", "if (tone_map == 2u)"] {
            let start = source.find(branch).expect("branch");
            let rest = &source[start..];
            let end = rest.find("\n    }").expect("branch end");
            let body = &rest[..end];
            assert!(
                body.contains("float out_range_nits = max(dst_peak - dst_black, 0.000001);"),
                "{branch} must scale in linear nits"
            );
            assert!(
                body.contains("nits_from_pq(x)"),
                "{branch} must decode the PQ code before the curve"
            );
            assert!(
                body.contains("return pq_code("),
                "{branch} must re-encode the result"
            );
        }
    }

    #[test]
    fn hlsl_gamut_lut_samples_the_target_black_to_peak_axis() {
        // libplacebo's LUT I axis is [target black, target peak]; a backend
        // that samples `ipt.x / peak` again would diverge from the generated
        // LUT. The lattice position must also be remapped to the texel-center
        // coordinate (libplacebo's `texel_scale`), or the zero-chroma texel at
        // the low end of the C axis crushes saturation.
        let source = std::str::from_utf8(SHADER_SOURCE).unwrap();
        assert!(source.contains("float lut_min = pq_code(tone_map_extra.z);"));
        assert!(source.contains("clamp((ipt.x - lut_min) / lut_range, 0.0, 1.0)"));
        assert!(source.contains("pos.y * (31.0 / 32.0) + 0.5 / 32.0"));
        assert!(source.contains("pos.x * (47.0 / 48.0) + 0.5 / 48.0"));
    }

    #[test]
    fn overlay_uniforms_enable_scene_linear_only_for_hdr10() {
        let hdr10 =
            OverlayUniforms::rgba_plane(0, 0, 1, 1, 1, 1, D3d11OutputMode::Hdr10.target_color());
        let sdr =
            OverlayUniforms::rgba_plane(0, 0, 1, 1, 1, 1, D3d11OutputMode::Sdr.target_color());

        assert_eq!(mem::size_of::<OverlayUniforms>(), 80);
        assert_eq!(hdr10.ui_nits[0], 203.0);
        assert_eq!(hdr10.ui_nits[1], 203.0);
        assert_eq!(sdr.ui_nits[1], 0.0);
    }

    #[test]
    fn dxgi_hdr10_metadata_preserves_decoded_subnit_mastering_peak() {
        use crate::ffmpeg::{DecoderBackend, DecoderOutputFrame, Demuxer};
        use crate::renderer::VideoFramePayload;

        let path = crate::test_manifest_dir().join("testdata/software/av1-subnit.ivf");
        let mut demuxer = Demuxer::open_path(path).unwrap();
        let mut decoder = demuxer.open_decoder(0).unwrap();
        let packet = demuxer.read_packet().unwrap().unwrap();
        decoder.send_packet(&packet).unwrap();
        decoder.send_eof().unwrap();
        let DecoderOutputFrame::Frame(frame) = decoder.receive_frame().unwrap() else {
            panic!("expected the PQ fixture's frame");
        };
        let player_frame = PlayerVideoFrame {
            frame: VideoFramePayload::from_decoded(frame).unwrap(),
            decode_backend: DecoderBackend::Software,
            pts: None,
            media_time: Duration::ZERO,
            late_by: None,
            generation: 0,
            scene_avg_nits: None,
        };

        let metadata = dxgi_hdr10_metadata(source_color_for_frame(&player_frame));
        // DXGI encodes the fixture's 0.5 nit mastering peak in whole nits.
        assert_eq!(metadata.MaxMasteringLuminance, 1);
    }

    #[test]
    fn dxgi_hdr10_metadata_uses_source_mastering_values() {
        let source = SourceColorState::new(ColorPrimaries::Bt2020, TransferFunction::Pq)
            .hdr_metadata(Some(crate::renderer::pipeline::HdrMetadata::new(
                Some(crate::renderer::pipeline::MasteringDisplayMetadata {
                    display_primaries: Some([
                        Chromaticity::new(0.708, 0.292),
                        Chromaticity::new(0.170, 0.797),
                        Chromaticity::new(0.131, 0.046),
                    ]),
                    white_point: Some(Chromaticity::new(0.3127, 0.3290)),
                    min_luminance_nits: Some(0.005),
                    max_luminance_nits: Some(1000.0),
                }),
                Some(crate::renderer::pipeline::ContentLightMetadata {
                    max_content_light_level_nits: 4000,
                    max_frame_average_light_level_nits: 450,
                }),
            )));

        let metadata = dxgi_hdr10_metadata(source);

        assert_eq!(metadata.RedPrimary, [35400, 14600]);
        assert_eq!(metadata.GreenPrimary, [8500, 39850]);
        assert_eq!(metadata.BluePrimary, [6550, 2300]);
        assert_eq!(metadata.WhitePoint, [15635, 16450]);
        assert_eq!(metadata.MaxMasteringLuminance, 1000);
        assert_eq!(metadata.MinMasteringLuminance, 50);
        assert_eq!(metadata.MaxContentLightLevel, 4000);
        assert_eq!(metadata.MaxFrameAverageLightLevel, 450);
    }

    #[test]
    fn hdr10_requires_an_active_hdr_desktop_output() {
        let mut desc = DXGI_OUTPUT_DESC1::default();
        desc.AttachedToDesktop = BOOL(1);
        desc.ColorSpace = DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709;
        assert!(!display_hdr10_active(Some(&desc)));

        desc.ColorSpace = DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
        assert!(display_hdr10_active(Some(&desc)));

        desc.AttachedToDesktop = BOOL(0);
        assert!(!display_hdr10_active(Some(&desc)));
        assert!(!display_hdr10_active(None));
    }

    #[test]
    fn pq_sources_promote_to_hdr10_only_when_output_mode_allows_hdr() {
        use crate::renderer::output::OutputMode;

        let pq = SourceColorState::new(ColorPrimaries::Bt2020, TransferFunction::Pq);
        let sdr = SourceColorState::new(ColorPrimaries::Bt709, TransferFunction::Srgb);

        assert!(hdr10_requested_for_source(
            OutputMode::auto(10_000.0 / 203.0),
            pq
        ));
        assert!(hdr10_requested_for_source(OutputMode::auto(1.0), pq));
        assert!(hdr10_requested_for_source(OutputMode::apple_edr(4.0), pq));
        assert!(hdr10_requested_for_source(
            OutputMode::extended_linear(4.0),
            pq
        ));
        assert!(!hdr10_requested_for_source(OutputMode::apple_edr(1.0), pq));
        assert!(!hdr10_requested_for_source(
            OutputMode::extended_linear(1.0),
            pq
        ));
        assert!(!hdr10_requested_for_source(OutputMode::Sdr, pq));
        assert!(!hdr10_requested_for_source(OutputMode::auto(4.0), sdr));
    }

    #[test]
    fn output_status_reports_hdr_fallback_reason_until_hdr10_activates() {
        let mut renderer = D3d11Renderer::with_config(MetalRendererConfig {
            output_mode: crate::renderer::output::OutputMode::auto(10_000.0 / 203.0),
            ..MetalRendererConfig::default()
        })
        .unwrap();
        assert_eq!(
            renderer.output_status().fallback_reason,
            OutputFallbackReason::None
        );

        renderer.output_fallback_reason = OutputFallbackReason::DisplayHdrUnsupported;
        assert_eq!(
            renderer.output_status().fallback_reason,
            OutputFallbackReason::DisplayHdrUnsupported
        );

        renderer.stats.hdr10_output_active = true;
        assert_eq!(
            renderer.output_status().fallback_reason,
            OutputFallbackReason::None
        );
    }
}
