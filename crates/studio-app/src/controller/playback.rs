// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Convert only the newest frame at paint time, on the window's own device.
//! The queue orders our writes, conversion and Slint's draw without a readback.

use std::rc::Rc;

use slint::{ComponentHandle, GraphicsAPI, Image, RenderingState, wgpu_30::wgpu};
use studio_domain::preview::{MAX_PICTURE_BYTES, MAX_PICTURE_EDGE};

use super::Controller;
use crate::engine::{Picture, Planes};
use crate::ui::{AppWindow, Playback};

pub(super) struct VideoGpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    converter: Option<Converter>,
}

impl Controller {
    pub(crate) fn install_playback(
        self: &Rc<Self>,
        window: &AppWindow,
        mut after_draw: impl FnMut() + 'static,
    ) {
        let weak = Rc::downgrade(self);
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
                        && limits.max_storage_buffers_per_shader_stage >= 1
                        && limits.max_storage_buffer_binding_size >= u64::from(MAX_PICTURE_BYTES)
                        && limits.max_buffer_size >= u64::from(MAX_PICTURE_BYTES)
                        && limits.max_storage_textures_per_shader_stage >= 1
                        && limits.max_compute_invocations_per_workgroup >= 64;
                    ctl.video_gpu.replace(supported.then(|| VideoGpu {
                        device: device.clone(),
                        queue: queue.clone(),
                        converter: None,
                    }));
                    ctl.session.borrow_mut().set_planar_playback(supported);
                }
                RenderingState::RenderingTeardown => {
                    ctl.session.borrow_mut().set_planar_playback(false);
                    ctl.video_gpu.take();
                    if playback.get_image().to_wgpu_30_texture().is_some() {
                        let view = ctl.session.borrow().preview().view();
                        ctl.show_picture(&window, view.picture.as_ref());
                    }
                }
                _ => {}
            }
        });
    }

    pub(super) fn show_picture(&self, window: &AppWindow, picture: Option<&Picture>) {
        // The redraw handler already selected the newest picture. Submit it
        // before Slint starts drawing so changing the image needs no second paint.
        let playback = window.global::<Playback>();
        if let Some(gpu) = self.video_gpu.borrow_mut().as_mut() {
            if let Some(frame) = picture.and_then(Picture::planes) {
                let converter = gpu
                    .converter
                    .get_or_insert_with(|| Converter::new(&gpu.device));
                if let Some(image) = converter.convert(&gpu.device, &gpu.queue, frame) {
                    playback.set_image(image);
                    return;
                }
            }
            gpu.converter = None;
        }
        playback.set_image(picture.map_or_else(Image::default, |p| Image::from_rgb8(p.rgb())));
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
        // Upload the wire payload in one contiguous copy, reusing mapped
        // staging memory. Only the final word may need padding.
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let size = wgpu::BufferSize::new(textures.samples.size())?;
        textures
            .staging
            .write_buffer(&mut encoder, &textures.samples, 0, size)
            .slice(..frame.data.len())
            .copy_from_slice(&frame.data);
        textures.staging.finish();
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, group, &[]);
            pass.dispatch_workgroups(frame.width.div_ceil(8), frame.height.div_ceil(8), 1);
        }
        queue.submit([encoder.finish()]);
        textures.staging.recall();
        Image::try_from(output.clone()).ok()
    }
}

struct Textures {
    key: (u32, u32, u8, studio_domain::preview::ColorMatrix),
    samples: wgpu::Buffer,
    staging: wgpu::util::StagingBelt,
    targets: [(wgpu::Texture, wgpu::BindGroup); 2],
}

impl Textures {
    fn new(device: &wgpu::Device, pipeline: &wgpu::ComputePipeline, frame: &Planes) -> Self {
        use wgpu::{TextureFormat as Format, TextureUsages as Usage, util::DeviceExt as _};
        let (w, h) = (frame.width, frame.height);
        let size = (frame.data.len() as u64).next_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT);
        let samples = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Studio planar samples"),
            size,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let (kr, kb) = frame.matrix.weights();
        let scale = if frame.depth == 8 { 1.0 } else { 4.0 };
        let params = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Studio SDR matrix"),
            contents: [kr, kb, scale, 0.0].map(f32::to_le_bytes).as_flattened(),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let target = || {
            let output = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("Studio playback"),
                size: wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: Format::Rgba8Unorm,
                usage: Usage::TEXTURE_BINDING
                    | Usage::STORAGE_BINDING
                    | Usage::RENDER_ATTACHMENT
                    | if cfg!(test) {
                        Usage::COPY_SRC
                    } else {
                        Usage::empty()
                    },
                view_formats: &[],
            });
            let view = output.create_view(&wgpu::TextureViewDescriptor::default());
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Studio playback"),
                layout: &pipeline.get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: samples.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: params.as_entire_binding(),
                    },
                ],
            });
            (output, group)
        };
        let targets = [target(), target()];
        Self {
            key: (w, h, frame.depth, frame.matrix),
            samples,
            staging: wgpu::util::StagingBelt::new(device.clone(), size),
            targets,
        }
    }
}

#[cfg(test)]
mod tests;
