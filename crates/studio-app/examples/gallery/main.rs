// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Developer-only interactive component gallery for Splot Studio's shared
//! Slint primitives (`ui/controls.slint`, `ui/tokens.slint`, `ui/focus.slint`).
//!
//! ```text
//! cargo run -p studio-app --example gallery -- dark compact dialog
//! ```
//!
//! Optional arguments: `light` or `dark`, `compact`, `dialog`.
//!
//! Compiled solely as an example target so the shipping `splot-studio` binary
//! carries zero gallery code or assets.

use slint::{ComponentHandle, LogicalSize};

#[allow(missing_docs, clippy::all, clippy::pedantic)]
mod gallery_ui {
    slint::slint! {
        #[edition = "1.19"]
        #[style = "native"]
        export { GalleryWindow, Palette } from "gallery.slint";
    }
}

use gallery_ui::{GalleryWindow, Palette};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut scheme = None;
    let mut compact = false;
    let mut dialog = false;

    for arg in &args {
        match arg.as_str() {
            "light" => scheme = Some(slint::language::ColorScheme::Light),
            "dark" => scheme = Some(slint::language::ColorScheme::Dark),
            "compact" => compact = true,
            "dialog" => dialog = true,
            other => {
                return Err(format!(
                    "unknown gallery option {other:?}; usage: gallery [light|dark] [compact] [dialog]"
                )
                .into());
            }
        }
    }

    let window = GalleryWindow::new()?;
    if let Some(scheme) = scheme {
        window.global::<Palette>().set_color_scheme(scheme);
    }
    if compact {
        window.window().set_size(LogicalSize::new(460.0, 540.0));
    }
    window.show()?;
    if dialog {
        window.invoke_open_dialog();
    } else {
        window.invoke_focus_action();
    }
    window.run()?;
    Ok(())
}
