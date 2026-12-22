// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Sample the display of a real Slint window. See `docs/HDR_DISPLAY.md`.

#![forbid(unsafe_code)]

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use slint::wgpu_30::{TextureImportError, WGPUConfiguration, wgpu};
use slint::winit_030::{WinitWindowAccessor, winit::monitor::MonitorHandle};
use slint::{ComponentHandle, GraphicsAPI, RenderingState};
use studio_app::NoticeWindow;

#[cfg(test)]
mod signal;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Support {
    Unknown,
    Unsupported,
    Supported,
}

#[derive(Clone, Copy)]
struct Headroom {
    current: f64,
    potential: f64,
    reference: f64,
}

impl Headroom {
    fn support(self) -> Support {
        if !self.current.is_finite()
            || !self.potential.is_finite()
            || self.current < 1.0
            || self.current > self.potential
        {
            Support::Unknown
        } else if self.potential > 1.0 {
            Support::Supported
        } else {
            Support::Unsupported
        }
    }
}

#[cfg(target_os = "macos")]
fn headroom(monitor: &MonitorHandle) -> Option<Headroom> {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSScreen;
    use objc2_foundation::{NSNumber, ns_string};
    use slint::winit_030::winit::platform::macos::MonitorHandleExtMacOS;

    let id = monitor.native_id();
    if id == 0 {
        return None;
    }
    // NSScreen.CGDirectDisplayID needs macOS 26. Match the window's screen
    // by its display number on all supported versions, including macOS 15.
    let screens = NSScreen::screens(MainThreadMarker::new()?);
    let screen = screens.iter().find(|screen| {
        screen
            .deviceDescription()
            .objectForKey(ns_string!("NSScreenNumber"))
            .and_then(|n| n.downcast::<NSNumber>().ok())
            .is_some_and(|n| n.as_u32() == id)
    })?;
    Some(Headroom {
        current: screen.maximumExtendedDynamicRangeColorComponentValue(),
        potential: screen.maximumPotentialExtendedDynamicRangeColorComponentValue(),
        reference: screen.maximumReferenceExtendedDynamicRangeColorComponentValue(),
    })
}

#[cfg(not(target_os = "macos"))]
fn headroom(_: &MonitorHandle) -> Option<Headroom> {
    None
}

fn sample(window: &slint::Window) {
    // Read both values on every sample. The same monitor can lose headroom
    // without a move, a resize or a change to the scale factor.
    let monitor = window
        .with_winit_window(slint::winit_030::winit::window::Window::current_monitor)
        .flatten();
    let name = monitor.as_ref().and_then(MonitorHandle::name);
    let range = monitor.as_ref().and_then(headroom);
    println!("{}", describe(name.as_deref(), range));
}

fn describe(name: Option<&str>, range: Option<Headroom>) -> String {
    let name = name.unwrap_or("Unknown monitor").escape_debug();
    let support = range.map_or(Support::Unknown, Headroom::support);
    let Some(range) = range.filter(|_| support != Support::Unknown) else {
        return format!("{name}. EDR unknown.");
    };
    let reference = if range.reference > 0.0 && range.reference.is_finite() {
        format!("{:.3}×", range.reference)
    } else {
        "unavailable".into()
    };
    format!(
        "{name}. EDR {support:?}. Current {:.3}×, potential {:.3}×, reference {reference}.",
        range.current, range.potential
    )
}

fn import(device: &wgpu::Device, format: wgpu::TextureFormat) -> Support {
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("Studio display probe"),
        size: wgpu::Extent3d::default(),
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    // Pop every scope in reverse order before interpreting Slint's result.
    let errors = [internal, memory, validation].map(|scope| ready(scope.pop()));
    if errors.iter().any(|result| !matches!(result, Ok(None))) {
        return Support::Unknown;
    }
    match slint::Image::try_from(texture) {
        Ok(_) => Support::Supported,
        Err(TextureImportError::InvalidFormat) => Support::Unsupported,
        Err(_) => Support::Unknown,
    }
}

fn texture_support(api: &GraphicsAPI<'_>) -> [Support; 2] {
    let GraphicsAPI::WGPU30 { device, .. } = api else {
        return [Support::Unknown; 2];
    };
    let info = device.adapter_info();
    let driver = if info.driver.is_empty() {
        "unknown"
    } else {
        &info.driver
    };
    println!(
        "GPU {}, backend {:?}, driver {driver}",
        info.name, info.backend
    );
    [
        wgpu::TextureFormat::Rgba8Unorm,
        wgpu::TextureFormat::Rgba16Float,
    ]
    .map(|format| import(device, format))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut software = false;
    let mut samples = 1;
    for arg in std::env::args_os().skip(1) {
        match arg.to_str() {
            Some("--software") => software = true,
            Some("--watch") => samples = 60,
            _ => return Err("Use display_probe [--software] [--watch].".into()),
        }
    }
    println!("Studio HDR output unsupported. The viewer uses an 8-bit diagnostic image.");
    let backend = slint::BackendSelector::new();
    if software {
        backend.renderer_name("software".into()).select()?;
        println!("Software renderer. GPU texture import does not apply.");
    } else {
        backend
            .require_wgpu_30(WGPUConfiguration::default())
            .select()?;
    }
    let window = NoticeWindow::new()?;
    window.set_heading("Display probe".into());
    window
        .set_message("Check the terminal for display details. Studio keeps HDR output off.".into());
    window.on_quit_requested(|| {
        let _ = slint::quit_event_loop();
    });
    // A sleeping display can report an NSScreen before Slint creates a device.
    let imports = Rc::new(Cell::new([Support::Unknown; 2]));
    if !software {
        let active = Rc::clone(&imports);
        window
            .window()
            .set_rendering_notifier(move |state, api| match state {
                RenderingState::RenderingSetup => active.set(texture_support(api)),
                RenderingState::RenderingTeardown => active.set([Support::Unknown; 2]),
                _ => {}
            })?;
    }
    let weak = window.as_weak();
    let timer = slint::Timer::default();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_secs(1),
        move || {
            if let Some(window) = weak.upgrade() {
                sample(window.window());
                if !software {
                    let [rgba, half] = imports.get();
                    println!("Slint image import. Rgba8Unorm {rgba:?}, Rgba16Float {half:?}.");
                }
            }
            samples -= 1;
            if samples == 0 {
                let _ = slint::quit_event_loop();
            }
        },
    );
    window.run()?;
    Ok(())
}

#[test]
fn changing_screens_and_losing_headroom_replaces_the_reading() {
    let a = Headroom {
        current: 1.5,
        potential: 8.0,
        reference: 0.0,
    };
    let b = Headroom {
        current: 1.0,
        potential: 1.0,
        reference: 0.0,
    };
    let now = |name, reading| describe(Some(name), Some(reading));
    assert!(now("A", a).contains("Current 1.500×"));
    let reduced = now("A", Headroom { current: 1.0, ..a });
    assert!(reduced.contains("EDR Supported. Current 1.000×"));
    assert!(reduced.contains("reference unavailable"));
    assert!(now("B", b).contains("B. EDR Unsupported"));
    assert_eq!(describe(Some("B"), None), "B. EDR unknown.");
    assert_eq!(describe(None, None), "Unknown monitor. EDR unknown.");
}

#[test]
fn potential_and_current_headroom_can_differ() {
    for (current, potential, expected) in [
        (1.2, 16.0, Support::Supported),
        (1.0, 16.0, Support::Supported),
        (1.0, 1.0, Support::Unsupported),
        (1.5, 1.0, Support::Unknown),
        (0.0, 1.0, Support::Unknown),
        (1.0, f64::INFINITY, Support::Unknown),
        (f64::NAN, 1.0, Support::Unknown),
    ] {
        let reading = Headroom {
            current,
            potential,
            reference: 0.0,
        };
        assert_eq!(reading.support(), expected);
    }
}

// The native backend returns ready futures. Never wait on the window thread.
fn ready<T>(future: impl Future<Output = T>) -> Result<T, &'static str> {
    use std::task::{Context, Poll, Waker};
    match std::pin::pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(value) => Ok(value),
        Poll::Pending => Err("The GPU request is pending."),
    }
}

#[test]
#[ignore = "requires a wgpu adapter"]
fn failed_allocation_does_not_decide_texture_support() -> Result<(), Box<dyn std::error::Error>> {
    use wgpu::TextureFormat::{Bc1RgbaUnorm, Rgba8Unorm, Rgba16Float};
    let instance = wgpu::Instance::default();
    let adapter = ready(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))??;
    let (device, _queue) = ready(adapter.request_device(&wgpu::DeviceDescriptor::default()))??;
    // A 1 × 1 texture does not fit a BC1 block.
    assert_eq!(import(&device, Bc1RgbaUnorm), Support::Unknown);
    assert_eq!(import(&device, Rgba8Unorm), Support::Supported);
    assert_eq!(import(&device, Rgba16Float), Support::Unsupported);
    Ok(())
}
