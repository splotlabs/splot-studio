// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Compiled controls and per-delivery assertions for the paired clock vector.

use slint::platform::PointerEventButton;
use slint::private_unstable_api::re_exports::{
    AccessibleStringProperty as Property, ComplexText, SimpleText,
};

use super::*;

pub(super) fn paired(row: u64) -> Position {
    Position {
        a: Some(row),
        b: Some(row),
    }
}

fn visit(item: &ItemRc, check: &mut impl FnMut(&ItemRc)) {
    check(item);
    let mut child = item.first_child();
    while let Some(node) = child {
        visit(&node, check);
        child = node.next_sibling();
    }
}

impl Rig {
    fn tab_to(&self, property: Property, text: &str) -> ItemRc {
        let window = WindowInner::from_pub(self.window.window());
        for step in 0..120 {
            if step > 0 {
                self.press(Key::Tab);
            }
            let Some(focus) = window.focus_item.borrow().upgrade() else {
                continue;
            };
            let tree = vtable::VRc::borrow_pin(focus.item_tree());
            let nodes = tree.as_ref().get_item_tree();
            for index in std::iter::successors(Some(focus.index()), |&index| {
                (index != 0).then(|| nodes.as_slice()[index as usize].parent_index())
            }) {
                let item = ItemRc::new(focus.item_tree().clone(), index);
                if item
                    .accessible_string_property(property)
                    .is_some_and(|s| s.starts_with(text))
                {
                    slint::platform::update_timers_and_animations();
                    self.frame();
                    let deadline = Instant::now() + PLAY_TIMEOUT;
                    while self.window.window().has_active_animations() {
                        assert!(Instant::now() < deadline);
                        std::thread::sleep(Duration::from_millis(15));
                        slint::platform::update_timers_and_animations();
                        self.frame();
                    }
                    return item;
                }
            }
        }
        unreachable!("Tab did not reach {text}")
    }

    pub(super) fn button(&self, label: &str) -> ItemRc {
        let item = self.tab_to(Property::Label, label);
        assert_eq!(
            item.accessible_string_property(Property::Label).as_deref(),
            Some(label)
        );
        assert!(
            item.accessible_string_property(Property::Description)
                .is_some_and(|s| s.contains("Play or pause paired outputs"))
        );
        item
    }

    pub(super) fn click(&self, item: &ItemRc) {
        let rect = item.geometry();
        let start = item.map_to_window(rect.origin);
        let end = item.map_to_window(rect.max());
        let window = self.window.window();
        let size = window.size().to_logical(window.scale_factor());
        assert!(
            item.is_visible()
                && start.x >= 0.
                && start.y >= 0.
                && end.x <= size.width
                && end.y <= size.height,
            "clipped button {start:?} to {end:?} in {size:?}"
        );
        let center = item.map_to_window(rect.center());
        let position = slint::LogicalPosition::new(center.x, center.y);
        let button = PointerEventButton::Left;
        window.dispatch_event(WindowEvent::PointerMoved { position });
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
        assert!(
            self.picture_inputs
                .borrow()
                .contains(&PictureInput::PlayPause),
            "{:?}",
            self.picture_inputs.borrow()
        );
    }

    pub(super) fn check_transport_bounds(&mut self) {
        self.click(&self.button("Play"));
        self.inputs();
        self.render_all();
        assert!(self.area().get_playing());
        self.click(&self.button("Pause"));
        self.settle("paused by pointer", PLAY_TIMEOUT, |s| {
            !s.compare_pictures().is_playing()
        });
    }

    pub(super) fn check_shortcuts(&mut self) {
        self.picture_inputs
            .borrow_mut()
            .push(self.mode_input("Wipe"));
        self.settle("wipe keyboard shortcuts", ANSWER_TIMEOUT, |s| {
            pictures::view(s.compare_pictures()).arrangement == pictures::Arrangement::Wipe
        });
        self.button("Play");
        self.hold(Key::Return);
        self.hold(" ");
        self.tab_to(Property::Description, "Left and Right step one row.");
        self.hold(" ");
        self.hold("p");
    }

    fn hold(&self, text: impl Into<SharedString>) {
        let text = text.into();
        let window = self.window.window();
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyPressRepeated { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
        assert_eq!(self.picture_inputs.take(), [PictureInput::PlayPause]);
    }

    fn check_buffering_ui(&self) {
        let status = self.area().get_playback_status();
        assert!(self.area().get_buffering() && self.area().get_playback_problem());
        assert!(status.starts_with("Buffering side B"), "{status}");
        let root = ItemRc::new_root(WindowInner::from_pub(self.window.window()).component());
        let mut badge = false;
        let mut polite = false;
        visit(&root, &mut |item| {
            if !item.is_visible() {
                return;
            }
            if item.accessible_string_property(Property::Label).as_ref() == Some(&status)
                && item
                    .accessible_string_property(Property::LiveRegion)
                    .is_some_and(|s| s.eq_ignore_ascii_case("polite"))
            {
                polite = true;
            }
            if !item.is_accessible() {
                let text = item
                    .downcast::<ComplexText>()
                    .map(|t| {
                        ComplexText::FIELD_OFFSETS
                            .text()
                            .apply_pin(t.as_pin_ref())
                            .get()
                    })
                    .or_else(|| {
                        item.downcast::<SimpleText>().map(|t| {
                            SimpleText::FIELD_OFFSETS
                                .text()
                                .apply_pin(t.as_pin_ref())
                                .get()
                        })
                    });
                badge |= text.as_ref() == Some(&status);
            }
        });
        assert!(
            badge && polite,
            "buffering badge={badge}, polite status={polite}"
        );
    }

    // Progress is coalesced. A fast worker can send the finished pair
    // before the writer sees Buffering. Hold the real delivery and advance
    // the session's paired clock with only A ready. The engine's C05 test
    // separately gates the B decoder until its writer observes the status.
    fn delay_b(&mut self, route: Route, generation: u64, row: u64) {
        use studio_domain::compare::{
            ASSUMED_PLAYBACK_RATE, PairContent, PairPlaybackPolicy, PairScheduler, SchedulerStep,
        };
        use studio_domain::protocol::Envelope;

        let Status::Ready(session) = self.session.compare().status() else {
            unreachable!("expected a verified pair")
        };
        let policy = PairPlaybackPolicy::for_content(PairContent::Sides);
        let schedule = session
            .playback_schedule(ASSUMED_PLAYBACK_RATE, policy)
            .unwrap_or_else(|e| unreachable!("{e}"));
        let mut clock = PairScheduler::new(generation, schedule, row, Duration::ZERO);
        let fetches = clock.next_fetches();
        let [a, b] = fetches.as_slice() else {
            unreachable!("expected both outputs")
        };
        assert_eq!((a.side, b.side), (Side::A, Side::B));
        let now = clock.due_for(row) + Duration::from_millis(1);
        let SchedulerStep::Buffering {
            row: waiting,
            waiting_for,
        } = clock.on_side_ready(generation, a.side, a.ordinal, now)
        else {
            unreachable!("B is still pending past its deadline")
        };
        assert_eq!((waiting, waiting_for), (row, WaitingSide::SideB));
        let status = Event::ComparePlaybackStatus {
            generation,
            row: waiting,
            state: PairPlaybackState::Buffering { waiting_for },
            displayed: clock.displayed(),
            dropped: clock.dropped(),
        };
        self.session.deliver(
            route,
            Delivery::Event(Envelope::new(generation, status)),
            Instant::now(),
        );
    }

    fn next_pair(&mut self, row: u64, check_delay: bool) {
        self.on_pair(row, check_delay, || {});
    }

    // Consume one event at a time. Never let a later row or EOF satisfy a
    // mode change, or a paused still request supply the seek target.
    pub(super) fn on_pair(&mut self, row: u64, check_delay: bool, before_draw: impl FnOnce()) {
        self.inputs();
        let generation = self.session.compare_pictures().requests();
        let previous = pictures::view(self.session.compare_pictures()).presented;
        let deadline = Instant::now() + PLAY_TIMEOUT;
        let mut delayed = false;
        loop {
            let (route, delivery, _ack) = self
                .rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|e| unreachable!("waiting for pair {row}: {e}"));
            let on_b = matches!(&delivery, Delivery::Event(event) if matches!(event.body,
                Event::ComparePlaybackStatus { generation: g, row: r, state: PairPlaybackState::Buffering {waiting_for: WaitingSide::SideB}, .. }
                if g == generation && r == row));
            if check_delay && !delayed && matches!(delivery, Delivery::Pairs(_)) {
                self.delay_b(route, generation, row);
                self.render_all();
                self.check_buffering_ui();
                assert_eq!(
                    pictures::view(self.session.compare_pictures()).presented,
                    previous
                );
                delayed = true;
            }
            self.session.deliver(route, delivery, Instant::now());
            let view = pictures::view(self.session.compare_pictures());
            assert!(
                view.playing,
                "playback stopped before {row}: {}",
                view.playback_status
            );
            if view.presented != previous {
                assert_eq!(view.presented, Some((generation, paired(row))));
                assert_eq!(self.session.compare_position(), Some(paired(row)));
                assert_eq!(view.message, "");
                before_draw();
                self.render_all();
                assert!(self.area().get_playing());
                assert_eq!(self.area().get_state(), StageState::Picture);
                assert!(!check_delay || delayed);
                return;
            }
            if on_b && check_delay {
                self.render_all();
                self.check_buffering_ui();
                assert_eq!(view.presented, previous);
            }
        }
    }

    pub(super) fn check_live_transport(&mut self) {
        self.inspect_pairs.store(true, Ordering::Relaxed);
        self.click(&self.button("Play"));
        self.next_pair(0, true);
        assert!(self.area().get_single());
        self.button("Pause");
        self.picture_inputs.borrow_mut().extend([
            self.mode_input("Wipe"),
            PictureInput::Wipe(350),
            PictureInput::Wipe(650),
            PictureInput::Seek(3),
        ]);
        self.next_pair(3, false);
        assert_eq!(self.area().get_arrangement(), CompareArrangement::Wipe);
        assert!(self.area().get_first_label().ends_with("output 4"));
        assert!(self.area().get_second_label().ends_with("output 4"));
        self.picture_inputs
            .borrow_mut()
            .extend([self.mode_input("Side by Side"), PictureInput::Seek(7)]);
        self.next_pair(7, true);
        assert_eq!(self.area().get_arrangement(), CompareArrangement::Two);
        assert!(self.area().get_first_label().ends_with("output 8"));
        assert!(self.area().get_second_label().ends_with("output 8"));
        self.picture_inputs
            .borrow_mut()
            .push(self.mode_input("Difference"));
        self.next_pair(7, false);
        assert!(self.area().get_difference());
        for row in [1, 8, 3, 5] {
            self.area().invoke_seek(row);
            self.inputs();
            assert!(self.session.compare_pictures().is_playing());
            assert_eq!(
                pictures::view(self.session.compare_pictures())
                    .presented
                    .map(|p| p.1),
                Some(paired(7))
            );
        }
        self.next_pair(5, false);
        self.inspect_pairs.store(false, Ordering::Relaxed);
        self.press(Key::Return);
        assert!(
            self.picture_inputs
                .borrow()
                .contains(&PictureInput::PlayPause)
        );
        self.settle("paused at output 5", PLAY_TIMEOUT, |s| {
            !s.compare_pictures().is_playing()
        });
        assert!(!self.area().get_buffering());
    }
}
