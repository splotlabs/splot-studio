// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

@group(0) @binding(0) var luma: texture_2d<u32>;
@group(0) @binding(1) var cb: texture_2d<u32>;
@group(0) @binding(2) var cr: texture_2d<u32>;
@group(0) @binding(3) var output_rgb: texture_storage_2d<rgba8unorm, write>;
@group(0) @binding(4) var<uniform> params: vec4<f32>;

// Same nearest chroma grid and limited-range SDR transform as preview::rgb_transform.
@compute @workgroup_size(8, 8)
fn convert(@builtin(global_invocation_id) id: vec3<u32>) {
    let p = id.xy;
    if any(p >= textureDimensions(luma)) { return; }
    let kr = params.x;
    let kb = params.y;
    let scale = params.z;
    let y = (f32(textureLoad(luma, p, 0).r) - 16.0 * scale) / (219.0 * scale);
    let u = (f32(textureLoad(cb, p / 2u, 0).r) - 128.0 * scale) / (224.0 * scale);
    let v = (f32(textureLoad(cr, p / 2u, 0).r) - 128.0 * scale) / (224.0 * scale);
    let r = y + 2.0 * (1.0 - kr) * v;
    let b = y + 2.0 * (1.0 - kb) * u;
    let kg = 1.0 - kr - kb;
    let g = y - (2.0 * kb * (1.0 - kb) / kg) * u - (2.0 * kr * (1.0 - kr) / kg) * v;
    let rgb = floor(clamp(vec3(r, g, b), vec3(0.0), vec3(1.0)) * 255.0 + 0.5) / 255.0;
    textureStore(output_rgb, p, vec4(rgb, 1.0));
}
