// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Rapid seeks with the compiled transport and the real preview worker.

use std::cell::RefCell;
use std::rc::Rc;

use slint::{ComponentHandle, PhysicalSize, platform::Key};
use studio_app::ComparePictures;
use studio_app::compare::pictures::Input;

#[path = "../examples/snapshot/compare.rs"]
mod compare;
mod window;

#[test]
fn the_latest_playback_seek_shows_both_requested_outputs() -> Result<(), Box<dyn std::error::Error>>
{
    let _platform = window::headless();
    let window = studio_app::new_window()?;
    window.window().set_size(PhysicalSize::new(1320, 840));
    window.show()?;
    let mut scene = compare::scenario("compare-seek", false)?.ok_or("Missing seek scenario.")?;
    scene.render(&window);
    let area = window.global::<ComparePictures>();
    assert!(area.get_playing());
    assert_eq!(area.get_row(), 3);
    assert!(area.get_first_label().ends_with("output 3"));
    assert!(area.get_second_label().ends_with("output 3"));

    let inputs = Rc::new(RefCell::new(Vec::new()));
    studio_app::bind_compare_pictures(&window, {
        let inputs = inputs.clone();
        move |input| inputs.borrow_mut().push(input)
    });
    for _ in 0..60 {
        window::press(&window, Key::Tab);
        window::press(&window, Key::Home);
        if inputs.borrow().iter().any(|i| matches!(i, Input::Seek(0))) {
            break;
        }
    }
    area.invoke_seek(1);
    area.invoke_seek(3);
    let mut seeks = Vec::new();
    for input in inputs.take() {
        if let Input::Seek(row) = input {
            seeks.push(row);
            scene.session.compare_pictures_input(input);
        }
    }
    assert_eq!(seeks, [0, 1, 3]);
    scene.wait_for_seek(3)?;
    scene.render(&window);
    assert!(area.get_playing());
    assert_eq!(area.get_row(), 3);
    assert!(area.get_first_label().ends_with("output 3"));
    assert!(area.get_second_label().ends_with("output 3"));
    Ok(())
}
