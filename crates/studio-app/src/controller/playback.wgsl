// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

@group(0) @binding(0) var<storage, read> samples: array<u32>;
@group(0) @binding(1) var output_rgb: texture_storage_2d<rgba8unorm, write>;
@group(0) @binding(2) var<uniform> params: vec4<f32>;

// The wire format packs the three planes back to back, even for odd sizes.
fn value(i: u32) -> f32 {
    if params.z == 1.0 {
        return f32((samples[i / 4u] >> ((i % 4u) * 8u)) & 255u);
    }
    return f32((samples[i / 2u] >> ((i % 2u) * 16u)) & 65535u);
}

// Same nearest chroma grid and limited-range SDR transform as preview::rgb_transform.
@compute @workgroup_size(8, 8)
fn convert(@builtin(global_invocation_id) id: vec3<u32>) {
    let p = id.xy;
    let size = textureDimensions(output_rgb);
    if any(p >= size) { return; }
    let chroma = (size + 1u) / 2u;
    let u_index = size.x * size.y + (p.y / 2u) * chroma.x + p.x / 2u;
    let v_index = u_index + chroma.x * chroma.y;
    let kr = params.x;
    let kb = params.y;
    let scale = params.z;
    let y = (value(p.y * size.x + p.x) - 16.0 * scale) / (219.0 * scale);
    let u = (value(u_index) - 128.0 * scale) / (224.0 * scale);
    let v = (value(v_index) - 128.0 * scale) / (224.0 * scale);
    let r = y + 2.0 * (1.0 - kr) * v;
    let b = y + 2.0 * (1.0 - kb) * u;
    let kg = 1.0 - kr - kb;
    let g = y - (2.0 * kb * (1.0 - kb) / kg) * u - (2.0 * kr * (1.0 - kr) / kg) * v;
    let rgb = floor(clamp(vec3(r, g, b), vec3(0.0), vec3(1.0)) * 255.0 + 0.5) / 255.0;
    textureStore(output_rgb, p, vec4(rgb, 1.0));
}
