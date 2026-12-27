// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Prepare the newest frame off the UI thread, on the window’s own device.
//! The queue orders our writes, conversion and Slint's draw without a readback.

use std::rc::Rc;
use std::sync::{Arc, Weak, mpsc};

use slint::{ComponentHandle, GraphicsAPI, Image, RenderingState, wgpu_30::wgpu};
use studio_domain::preview::{MAX_PICTURE_BYTES, MAX_PICTURE_EDGE};

use super::Controller;
use crate::engine::{Delivery, Picture, PictureSlot, Planes};
use crate::session::Route;
use studio_ui::{AppWindow, Playback};

pub(super) struct FrameImage {
    frame: Weak<Planes>,
    image: Image,
}

/// One picture that waits until the window has drawn the picture before it.
/// Pictures do not arrive in step with the display. Without this, two of them
/// in one refresh lose the first, and the next refresh has nothing new.
pub(super) struct Pace<T> {
    undrawn: bool,
    held: Option<T>,
}

impl<T> Pace<T> {
    const NEW: Self = Self {
        undrawn: false,
        held: None,
    };

    /// Gives `picture` back when the window can show it now. `last` pictures
    /// never wait, because a covered window can stay without a draw.
    fn ready(&mut self, picture: T, last: bool) -> Option<T> {
        if self.undrawn && !last {
            self.held = Some(picture);
            return None;
        }
        self.undrawn = true;
        Some(picture)
    }

    /// The window drew. Gives the picture that waited for this.
    const fn drawn(&mut self) -> Option<T> {
        self.undrawn = false;
        self.held.take()
    }

    /// Gives the picture that waits, to show it now.
    pub(super) fn release(&mut self) -> Option<T> {
        let held = self.held.take();
        self.undrawn |= held.is_some();
        held
    }
}

type Converted = (Arc<Planes>, Option<wgpu::Texture>);

pub(super) struct VideoGpu {
    sender: mpsc::SyncSender<Arc<Planes>>,
    /// Holds the conversion of `active`, so no other upload starts meanwhile.
    pace: Pace<Converted>,
    active: Option<(Route, Picture)>,
    next: Option<PictureSlot>,
    end: Option<studio_domain::protocol::Envelope<studio_domain::protocol::Event>>,
}

impl VideoGpu {
    fn start(device: wgpu::Device, queue: wgpu::Queue) -> Option<Self> {
        let (sender, receiver) = mpsc::sync_channel::<Arc<Planes>>(1);
        std::thread::Builder::new()
            .name("video-upload".into())
            .spawn(move || {
                let mut converter = None;
                while let Ok(frame) = receiver
                    .recv_timeout(std::time::Duration::from_secs(2))
                    .or_else(|_| {
                        converter = None;
                        receiver.recv()
                    })
                {
                    let gpu = converter.get_or_insert_with(|| Converter::new(&device));
                    studio_domain::zz("c0", 0);
                    let texture = gpu.convert(&device, &queue, &frame);
                    studio_domain::zz("c1", 0);
                    if post_ready((frame, texture)).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Self {
            sender,
            pace: Pace::NEW,
            active: None,
            next: None,
            end: None,
        })
    }

    fn submit(&mut self, route: Route, picture: Picture) -> Option<Picture> {
        if let Some(frame) = picture.planes()
            && self.sender.try_send(Arc::clone(frame)).is_ok()
        {
            self.active = Some((route, picture));
            None
        } else {
            Some(picture)
        }
    }
}

fn post_ready((frame, texture): Converted) -> Result<(), slint::EventLoopError> {
    slint::invoke_from_event_loop(move || {
        if let Some(ctl) = super::current() {
            studio_domain::zz("ub", 5);
            ctl.video_ready(frame, texture);
            studio_domain::zz("ue", 5);
        }
    })
}

impl Controller {
    // At most one upload in flight. While it runs the IPC reader keeps
    // replacing its own slot, so a slow display never builds a frame queue.
    pub(super) fn queue_video(self: &Rc<Self>, route: Route, delivery: &Delivery) -> bool {
        let mut state = self.video_gpu.borrow_mut();
        let Some(gpu) = state.as_mut() else {
            return false;
        };
        if let Some((origin, _)) = gpu.active.as_ref() {
            if *origin != route || gpu.end.is_some() {
                return false;
            }
            match delivery {
                Delivery::Pictures(slot) => gpu.next = Some(slot.clone()),
                Delivery::Event(event)
                    if matches!(
                        event.body,
                        studio_domain::protocol::Event::PlaybackEnded { .. }
                    ) =>
                {
                    gpu.end = Some(event.clone());
                    if let Some((frame, texture)) = gpu.pace.drawn() {
                        drop(state);
                        self.video_ready(frame, texture);
                    }
                }
                _ => return false,
            }
            return true;
        }
        let Delivery::Pictures(slot) = delivery else {
            return false;
        };
        if !self.session.borrow().preview().playing_document() {
            return false;
        }
        if let Some(picture) = slot.take()
            && let Some(picture) = gpu.submit(route, picture)
        {
            drop(state);
            self.consume_picture(route, picture);
        }
        true
    }

    fn consume_picture(self: &Rc<Self>, route: Route, picture: Picture) {
        let slot = PictureSlot::default();
        slot.put(picture);
        self.consume(route, Delivery::Pictures(slot));
    }

    /// Gives the played picture back when the window can show it now.
    pub(super) fn pace_playback(
        &self,
        route: Route,
        delivery: Delivery,
    ) -> Option<(Route, Delivery)> {
        match self.playback_pace.borrow_mut().as_mut() {
            Some(pace) => pace.ready((route, delivery), false),
            None => Some((route, delivery)),
        }
    }

    fn playback_drawn(&self) {
        let mut pace = self.playback_pace.borrow_mut();
        let Some(pace) = pace.as_mut() else { return };
        pace.undrawn = false;
        if pace.held.is_some() {
            // After this draw, not inside it. It fails only without a loop.
            let _ = slint::invoke_from_event_loop(|| {
                if let Some(ctl) = super::current() {
                    ctl.flush_playback();
                }
            });
        }
    }

    fn video_drawn(&self) {
        let held = self
            .video_gpu
            .borrow_mut()
            .as_mut()
            .and_then(|gpu| gpu.pace.drawn());
        if let Some(held) = held {
            // After this draw, not inside it. It fails only without a loop.
            let _ = post_ready(held);
        }
    }

    fn video_ready(self: &Rc<Self>, frame: Arc<Planes>, texture: Option<wgpu::Texture>) {
        let mut state = self.video_gpu.borrow_mut();
        let Some(gpu) = state.as_mut() else { return };
        if !gpu
            .active
            .as_ref()
            .and_then(|(_, p)| p.planes())
            .is_some_and(|p| Arc::ptr_eq(p, &frame))
        {
            return;
        }
        let last = gpu.end.is_some();
        let Some((frame, texture)) = gpu.pace.ready((frame, texture), last) else {
            return;
        };
        let Some((route, picture)) = gpu.active.take() else {
            return;
        };
        let next = gpu.next.take().and_then(|slot| slot.take());
        if self.updates.frozen() {
            gpu.pace = Pace::NEW;
            gpu.end = None;
            return;
        }
        let image = texture.and_then(|t| Image::try_from(t).ok());
        self.video_image.replace(image.map(|image| FrameImage {
            frame: Arc::downgrade(&frame),
            image,
        }));
        let next = next.and_then(|p| gpu.submit(route, p));
        let end = if gpu.active.is_none() {
            gpu.end.take()
        } else {
            None
        };
        drop(state);
        // The next picture can wait for a draw, and a picture from before a
        // seek changes nothing that would cause one.
        if let Some(window) = self.window.upgrade() {
            window.window().request_redraw();
        }
        studio_domain::zz("ready", picture.header.frame);
        self.consume_picture(route, picture);
        if let Some(picture) = next {
            self.consume_picture(route, picture);
        }
        if let Some(event) = end {
            self.consume(route, Delivery::Event(event));
        }
    }

    // A worker exit or another command is a barrier. Deliver only its latest
    // prior picture and ignore the outstanding upload when it completes.
    pub(super) fn finish_video(self: &Rc<Self>) {
        let mut state = self.video_gpu.borrow_mut();
        let Some(gpu) = state.as_mut() else { return };
        gpu.pace = Pace::NEW;
        let Some((route, picture)) = gpu.active.take() else {
            return;
        };
        let picture = gpu
            .next
            .take()
            .and_then(|slot| slot.take())
            .unwrap_or(picture);
        let end = gpu.end.take();
        drop(state);
        self.consume_picture(route, picture);
        if let Some(event) = end {
            self.consume(route, Delivery::Event(event));
        }
    }

    pub(crate) fn install_playback(
        self: &Rc<Self>,
        window: &AppWindow,
        mut after_draw: impl FnMut(&GraphicsAPI<'_>) + 'static,
    ) {
        let weak = Rc::downgrade(self);
        // A software window without a rendering notifier keeps RGB, and shows
        // each picture at once.
        let notified = window.window().set_rendering_notifier(move |state, api| {
            if matches!(state, RenderingState::AfterRendering) {
                studio_domain::zz("draw", 0);
                after_draw(api);
                if let Some(ctl) = weak.upgrade() {
                    ctl.video_drawn();
                    ctl.playback_drawn();
                }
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
                    ctl.graphics.follow(device);
                    let limits = device.limits();
                    let supported = limits.max_texture_dimension_2d >= u32::from(MAX_PICTURE_EDGE)
                        && limits.max_storage_buffers_per_shader_stage >= 1
                        && limits.max_storage_buffer_binding_size >= u64::from(MAX_PICTURE_BYTES)
                        && limits.max_buffer_size >= u64::from(MAX_PICTURE_BYTES)
                        && limits.max_storage_textures_per_shader_stage >= 1
                        && limits.max_compute_invocations_per_workgroup >= 64;
                    let gpu = supported
                        .then(|| VideoGpu::start(device.clone(), queue.clone()))
                        .flatten();
                    ctl.session.borrow_mut().set_planar_playback(gpu.is_some());
                    ctl.video_gpu.replace(gpu);
                }
                RenderingState::BeforeRendering => studio_domain::zz("bef", 0),
                RenderingState::RenderingTeardown => {
                    ctl.graphics.release(device);
                    ctl.session.borrow_mut().set_planar_playback(false);
                    ctl.finish_video();
                    ctl.video_gpu.take();
                    ctl.video_image.take();
                    if playback.get_image().to_wgpu_30_texture().is_some() {
                        let view = ctl.session.borrow().preview().view();
                        ctl.show_picture(&window, view.picture.as_ref());
                    }
                }
                _ => {}
            }
        });
        self.playback_pace
            .replace(notified.is_ok().then_some(Pace::NEW));
    }

    pub(super) fn show_picture(&self, window: &AppWindow, picture: Option<&Picture>) {
        let playback = window.global::<Playback>();
        if let Some(frame) = picture.and_then(Picture::planes)
            && let Some(ready) = self.video_image.borrow().as_ref()
            && ready.frame.as_ptr() == Arc::as_ptr(frame)
        {
            playback.set_image(ready.image.clone());
            return;
        }
        self.video_image.take();
        playback.set_image(picture.map_or_else(Image::default, |p| Image::from_rgb8(p.rgb())));
    }
}

struct Converter {
    pipeline: wgpu::ComputePipeline,
    textures: Option<Textures>,
    submissions: [Option<wgpu::SubmissionIndex>; 2],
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
            submissions: [None, None],
        }
    }

    fn convert(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: &Planes,
    ) -> Option<wgpu::Texture> {
        // The staging belt remaps asynchronously. Retire the older upload
        // before submitting a third, even across a format change. Only the
        // upload worker waits; a stalled device falls back to RGB.
        if let Some(index) = &self.submissions[0] {
            device
                .poll(wgpu::PollType::Wait {
                    submission_index: Some(index.clone()),
                    timeout: Some(std::time::Duration::from_millis(100)),
                })
                .ok()?;
        }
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
        self.submissions.swap(0, 1);
        self.submissions[1] = Some(queue.submit([encoder.finish()]));
        textures.staging.recall();
        Some(output.clone())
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
