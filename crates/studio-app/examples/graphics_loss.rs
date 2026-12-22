// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! `graphics_loss [LOSSES] [frame]`: destroys the graphics device of the real
//! window that many times, once by default, and checks that Studio draws again
//! each time. With `frame`, the loss is in the middle of a frame. Then wgpu
//! cannot free the window, and Studio must start a new process.
//!
//! It needs a display and a graphics device, so CI does not run it. On Linux,
//! `xvfb-run -s "-screen 0 1600x1000x24" sh -c "graphics_loss 2; sleep 10"`
//! also shows what a new process prints. `SPLOT_STUDIO_DATA_DIR` names the
//! data folder.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::{ComponentHandle, GraphicsAPI, PhysicalSize, wgpu_30::wgpu};

#[derive(Default)]
struct Seen {
    devices: usize,
    draws: usize,
    loss: Option<Instant>,
    /// The device to destroy between two frames.
    doomed: Option<wgpu::Device>,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let restarted = studio_app::graphics::restarted(&args);
    let losses: usize = match (&restarted, args.first()) {
        (None, Some(count)) => count.to_string_lossy().parse()?,
        (None, None) => 1,
        (Some(_), _) => 0,
    };
    let in_frame = args.get(1).is_some_and(|arg| arg == "frame");
    let processor = restarted.as_ref().is_some_and(|now| now.processor);
    let renderer = slint::BackendSelector::new();
    if processor {
        renderer.renderer_name("software".into()).select()?;
    } else {
        renderer
            .require_wgpu_30(slint::wgpu_30::WGPUConfiguration::default())
            .select()?;
    }
    let data = studio_app::instance::data_dir(std::env::var_os(studio_app::instance::DATA_DIR_VAR));
    let studio_app::Opening::Owner(mut prepared) = studio_app::prepare(data) else {
        return Err("Another process uses the data folder.".into());
    };
    if let Some(now) = restarted {
        println!("new process, processor {}: {}", now.processor, now.notice);
        prepared.startup.graphics = Some(now.notice);
        if processor {
            // This renderer reports no draws.
            slint::Timer::single_shot(Duration::from_secs(2), || {
                println!("The new process stays open.");
                let _ = slint::quit_event_loop();
            });
        }
    }
    let studio = studio_app::build(*prepared, Vec::new())?;
    let size = PhysicalSize::new(1300, 780);
    studio.window().window().set_size(size);
    let window = studio.window().as_weak();
    let seen = Rc::new(RefCell::new(Seen::default()));
    let state = Rc::clone(&seen);
    // Draws continue without input.
    let redraw = window.clone();
    let between = Rc::clone(&seen);
    let clock = slint::Timer::default();
    clock.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(50),
        move || {
            if let Some(device) = between.borrow_mut().doomed.take() {
                device.destroy();
            }
            if let Some(window) = redraw.upgrade() {
                window.window().request_redraw();
            }
        },
    );
    studio.run_observed(move |api| {
        let GraphicsAPI::WGPU30 { device, .. } = api else {
            return;
        };
        let mut seen = state.borrow_mut();
        if seen.draws == 0 {
            seen.devices += 1;
            if let Some(loss) = seen.loss.take() {
                println!("device {} after {:?}", seen.devices, loss.elapsed());
            }
        }
        seen.draws += 1;
        if seen.draws < 5 {
            return;
        }
        if seen.devices <= losses {
            seen.draws = 0;
            seen.loss = Some(Instant::now());
            if in_frame {
                device.destroy();
                // A driver reports a loss when Studio uses the device. After
                // `destroy`, wgpu reports it only when the queue is empty.
                let _ = device.poll(wgpu::PollType::wait_indefinitely());
            } else {
                seen.doomed = Some(device.clone());
            }
        } else {
            if let Some(window) = window.upgrade() {
                println!("window {:?}", window.window().size());
            }
            let _ = slint::quit_event_loop();
        }
    })?;
    let seen = seen.borrow();
    if processor {
        Ok(())
    } else if seen.loss.is_some() {
        println!("Studio started a new process.");
        Ok(())
    } else if seen.devices == losses + 1 {
        println!("Studio drew on {} devices.", seen.devices);
        Ok(())
    } else {
        Err(format!("{} of {} devices drew.", seen.devices, losses + 1).into())
    }
}
