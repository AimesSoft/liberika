// UI inputs are SDR RGB in BT.709 primaries. The linear HDR10 scene uses
// BT.2020 primaries and 1.0 = 203 nits, for both text and bitmap overlays.
fn ui_rgb(color: vec3<f32>, encoding: u32) -> vec3<f32> {
    if (encoding == 0u) {
        return color;
    }
    let rgb = pow(max(color, vec3<f32>(0.0)), vec3<f32>(2.2));
    if (encoding == 2u) {
        return vec3<f32>(
            dot(rgb, vec3<f32>(0.627404, 0.329283, 0.043313)),
            dot(rgb, vec3<f32>(0.069097, 0.919540, 0.011363)),
            dot(rgb, vec3<f32>(0.016391, 0.088013, 0.895596))
        );
    }
    return rgb;
}
