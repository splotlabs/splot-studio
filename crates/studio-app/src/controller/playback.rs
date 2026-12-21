// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Convert only the newest frame at paint time, on the window's own device.
//! The queue orders our writes, conversion and Slint's draw without a readback.

use std::rc::Rc;

use slint::{ComponentHandle, GraphicsAPI, Image, RenderingState, wgpu_30::wgpu};
use studio_domain::preview::MAX_PICTURE_EDGE;

use super::Controller;
use crate::engine::{Picture, Planes};
use crate::ui::{AppWindow, Playback};

impl Controller {
    pub(crate) fn install_playback(
        self: &Rc<Self>,
        window: &AppWindow,
        mut after_draw: impl FnMut() + 'static,
    ) {
        let weak = Rc::downgrade(self);
        let mut converter = None;
        // A software window without a rendering notifier keeps RGB.
        let _ = window.window().set_rendering_notifier(move |state, api| {
            if matches!(state, RenderingState::AfterRendering) {
                after_draw();
                return;
            }
            let (Some(ctl), GraphicsAPI::WGPU30 { device, queue, .. }) = (weak.upgrade(), api)
            else {
                return;
            };
            let Some(window) = ctl.window.upgrade() else {
                return;
            };
            let playback = window.global::<Playback>();
            match state {
                RenderingState::RenderingSetup => {
                    let limits = device.limits();
                    let supported = limits.max_texture_dimension_2d >= u32::from(MAX_PICTURE_EDGE)
                        && limits.max_storage_textures_per_shader_stage >= 1
                        && limits.max_compute_invocations_per_workgroup >= 64;
                    ctl.session.borrow_mut().set_planar_playback(supported);
                }
                RenderingState::BeforeRendering => {
                    let Some(frame) = ctl.pending_planes.take() else {
                        if playback.get_image().to_wgpu_30_texture().is_none() {
                            converter = None;
                        }
                        return;
                    };
                    let gpu = converter.get_or_insert_with(|| Converter::new(device));
                    let image = gpu.convert(device, queue, &frame).unwrap_or_else(|| {
                        ctl.session.borrow_mut().set_planar_playback(false);
                        Image::from_rgb8(frame.rgb())
                    });
                    playback.set_image(image);
                }
                RenderingState::RenderingTeardown => {
                    ctl.session.borrow_mut().set_planar_playback(false);
                    converter = None;
                    if playback.get_image().to_wgpu_30_texture().is_some()
                        || ctl.pending_planes.take().is_some()
                    {
                        let view = ctl.session.borrow().preview().view();
                        ctl.show_cpu_picture(&window, view.picture.as_ref());
                    }
                }
                _ => {}
            }
        });
    }

    pub(super) fn show_picture(&self, window: &AppWindow, picture: Option<&Picture>) {
        let planes = picture.and_then(Picture::planes).cloned();
        let pending = planes.is_some() && self.session.borrow().preview().planar;
        self.pending_planes.replace(planes);
        if pending {
            window.window().request_redraw();
        } else {
            self.show_cpu_picture(window, picture);
        }
    }

    fn show_cpu_picture(&self, window: &AppWindow, picture: Option<&Picture>) {
        self.pending_planes.take();
        window
            .global::<Playback>()
            .set_image(picture.map_or_else(Image::default, |p| Image::from_rgb8(p.rgb())));
    }
}

struct Converter {
    pipeline: wgpu::ComputePipeline,
    textures: Option<Textures>,
}

impl Converter {
    fn new(device: &wgpu::Device) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Studio YUV display"),
            source: wgpu::ShaderSource::Wgsl(include_str!("playback.wgsl").into()),
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("Studio YUV display"),
            layout: None,
            module: &module,
            entry_point: Some("convert"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });
        Self {
            pipeline,
            textures: None,
        }
    }

    fn convert(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: &Planes,
    ) -> Option<Image> {
        let key = (frame.width, frame.height, frame.depth, frame.matrix);
        if self.textures.as_ref().is_none_or(|t| t.key != key) {
            self.textures = Some(Textures::new(device, &self.pipeline, frame));
        }
        let textures = self.textures.as_mut()?;
        // Slint caches rounded clips by image identity. Alternate targets so
        // a new frame invalidates that cache even at identical dimensions.
        textures.targets.swap(0, 1);
        let (output, group) = &textures.targets[0];
        for (texture, data) in textures.planes.iter().zip(frame.slices()) {
            queue.write_texture(
                texture.as_image_copy(),
                data,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(texture.width() * if frame.depth == 8 { 1 } else { 2 }),
                    rows_per_image: None,
                },
                texture.size(),
            );
        }
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, group, &[]);
            pass.dispatch_workgroups(frame.width.div_ceil(8), frame.height.div_ceil(8), 1);
        }
        queue.submit([encoder.finish()]);
        Image::try_from(output.clone()).ok()
    }
}

struct Textures {
    key: (u32, u32, u8, studio_domain::preview::ColorMatrix),
    planes: [wgpu::Texture; 3],
    targets: [(wgpu::Texture, wgpu::BindGroup); 2],
}

impl Textures {
    fn new(device: &wgpu::Device, pipeline: &wgpu::ComputePipeline, frame: &Planes) -> Self {
        use wgpu::{TextureFormat as Format, TextureUsages as Usage, util::DeviceExt as _};
        let (w, h) = (frame.width, frame.height);
        let texture = |width, height, format, usage| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some("Studio playback"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: usage | Usage::TEXTURE_BINDING,
                view_formats: &[],
            })
        };
        let format = if frame.depth == 8 {
            Format::R8Uint
        } else {
            Format::R16Uint
        };
        let plane = |w, h| texture(w, h, format, Usage::COPY_DST);
        let chroma = || plane(w.div_ceil(2), h.div_ceil(2));
        let planes = [plane(w, h), chroma(), chroma()];
        let (kr, kb) = frame.matrix.weights();
        let scale = if frame.depth == 8 { 1.0 } else { 4.0 };
        let params = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Studio SDR matrix"),
            contents: &[kr, kb, scale, 0.0].map(f32::to_le_bytes).as_flattened(),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let target = || {
            let output = texture(
                w,
                h,
                Format::Rgba8Unorm,
                Usage::STORAGE_BINDING
                    | Usage::RENDER_ATTACHMENT
                    | if cfg!(test) {
                        Usage::COPY_SRC
                    } else {
                        Usage::empty()
                    },
            );
            let views = [&planes[0], &planes[1], &planes[2], &output]
                .map(|t| t.create_view(&wgpu::TextureViewDescriptor::default()));
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Studio playback"),
                layout: &pipeline.get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&views[0]),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&views[1]),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(&views[2]),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::TextureView(&views[3]),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: params.as_entire_binding(),
                    },
                ],
            });
            (output, group)
        };
        let targets = [target(), target()];
        Self {
            key: (w, h, frame.depth, frame.matrix),
            planes,
            targets,
        }
    }
}

#[cfg(test)]
mod tests;
