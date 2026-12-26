// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use std::task::{Context, Poll, Waker};

use studio_domain::preview::ColorMatrix;

use super::{Converter, Pace, Planes, wgpu};

// Native wgpu completes adapter and device requests synchronously.
fn ready<T>(request: impl Future<Output = T>) -> Result<T, &'static str> {
    match std::pin::pin!(request).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(value) => Ok(value),
        Poll::Pending => Err("native GPU request pending"),
    }
}

#[test]
fn a_picture_waits_for_the_draw_of_the_picture_before_it() {
    let mut pace = Pace::NEW;
    assert_eq!(pace.ready(1, false), Some(1));
    assert_eq!(pace.ready(2, false), None, "the window did not draw 1");
    assert_eq!(pace.drawn(), Some(2));
    assert_eq!(pace.ready(2, false), Some(2));
    assert_eq!(pace.drawn(), None);
    assert_eq!(pace.ready(3, false), Some(3), "the window drew 2");
    // Playback ended, and a covered window does not draw.
    assert_eq!(pace.ready(4, true), Some(4));
    assert_eq!(pace.ready(5, false), None);
    assert_eq!(pace.release(), Some(5), "a control message shows it");
    assert_eq!(pace.release(), None);
    assert_eq!(pace.ready(6, false), None, "the window did not draw 5");
}

#[test]
#[ignore = "requires a wgpu adapter"]
fn playback_shader_matches_sdr_and_reuses_textures() -> Result<(), Box<dyn std::error::Error>> {
    let instance = wgpu::Instance::default();
    let adapter = ready(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))??;
    let (device, queue) = ready(adapter.request_device(&wgpu::DeviceDescriptor::default()))??;
    let mut gpu = Converter::new(&device);
    // No readbacks or external polling between these uploads. The worker
    // must recycle staging even when consecutively submitted formats change.
    for seed in 0..12 {
        let frame = Planes::chart(if seed < 6 { 8 } else { 10 }, ColorMatrix::Bt709, seed);
        assert!(gpu.convert(&device, &queue, &frame).is_some());
    }
    for matrix in [ColorMatrix::Bt601, ColorMatrix::Bt709, ColorMatrix::Bt2020] {
        for depth in [8, 10] {
            let mut images = Vec::new();
            for seed in [11, 42, 75] {
                let frame = Planes::chart(depth, matrix, seed);
                let image = gpu
                    .convert(&device, &queue, &frame)
                    .ok_or("texture import failed")?;
                let output = slint::Image::try_from(image)
                    .ok()
                    .and_then(|image| image.to_wgpu_30_texture())
                    .ok_or("no GPU image")?;
                let read = device.create_buffer(&wgpu::BufferDescriptor {
                    label: None,
                    size: 3 * 256,
                    mapped_at_creation: false,
                    usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                });
                let mut encoder =
                    device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
                encoder.copy_texture_to_buffer(
                    output.as_image_copy(),
                    wgpu::TexelCopyBufferInfo {
                        buffer: &read,
                        layout: wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(256),
                            rows_per_image: None,
                        },
                    },
                    output.size(),
                );
                queue.submit([encoder.finish()]);
                read.map_async(wgpu::MapMode::Read, .., |result| assert!(result.is_ok()));
                device.poll(wgpu::PollType::wait_indefinitely())?;
                let bytes = read.get_mapped_range(..)?;
                for (i, p) in frame.rgb().as_slice().iter().enumerate() {
                    let j = (i / 5) * 256 + (i % 5) * 4;
                    assert_eq!(&bytes[j..j + 4], &[p.r, p.g, p.b, 255]);
                }
                images.push(output);
            }
            assert_ne!(images[0], images[1]);
            assert_eq!(images[0], images[2]);
        }
    }
    Ok(())
}
