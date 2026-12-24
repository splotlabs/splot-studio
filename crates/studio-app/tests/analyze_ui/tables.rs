// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Each table of an inspector shows more rows in a taller window, and its
//! keys and rows move the selection.

use slint::private_unstable_api::re_exports::{
    AccessibilityAction, AccessibleRole, AccessibleStringProperty, ItemRc, WindowInner,
};
use slint::{Model as _, ModelRc, Weak};
use studio_app::analysis::{Analysis as Model, LINE_BYTES, Step};
use studio_app::{
    BlockOverlay, CoefficientView, CompareState, Comparison, DecisionRows, EncoderDecisions,
    Layers, QualityMetrics,
};
use studio_domain::analysis::{DocumentSummary, Framing, ScanOutcome};
use studio_domain::job::SourceFingerprint;
use studio_domain::protocol::{Command, Event};

use super::*;

/// More rows than any window here shows.
const COUNT: i32 = 200;

/// A table with [`COUNT`] rows. Its callbacks set the selection as Rust does.
struct Table {
    label: &'static str,
    /// The tab of its pane in the narrow Analyze layout.
    pane: &'static str,
    fill: fn(&AppWindow),
    selected: fn(&AppWindow) -> i32,
}

const TABLES: [Table; 9] = [
    Table {
        label: "Elements",
        pane: "Navigator",
        fill: elements,
        selected: |w| w.global::<Analysis>().get_selected_row(),
    },
    Table {
        label: "Decoder regions",
        pane: "Inspector",
        fill: regions,
        selected: |w| w.global::<BlockOverlay>().get_selected_row(),
    },
    Table {
        label: "Exact transform coefficients",
        pane: "Inspector",
        fill: coefficients,
        selected: |w| w.global::<CoefficientView>().get_selected(),
    },
    Table {
        label: "Layer and metadata records",
        pane: "Inspector",
        fill: layers,
        selected: |w| w.global::<Layers>().get_selected(),
    },
    Table {
        label: "Captured entropy symbols",
        pane: "Inspector",
        fill: symbols,
        selected: |w| w.global::<EntropyView>().get_selected(),
    },
    Table {
        label: "Measured pairs",
        pane: "Inspector",
        fill: pairs,
        selected: |w| w.global::<QualityMetrics>().get_selected(),
    },
    Table {
        label: "FRAME CODINGS",
        pane: "Inspector",
        fill: decisions,
        selected: |w| w.global::<EncoderDecisions>().get_codings().selected,
    },
    Table {
        label: "SUPERBLOCK SEARCHES",
        pane: "Inspector",
        fill: decisions,
        selected: |w| w.global::<EncoderDecisions>().get_superblocks().selected,
    },
    Table {
        label: "BLOCK EVENTS",
        pane: "Inspector",
        fill: decisions,
        selected: |w| w.global::<EncoderDecisions>().get_events().selected,
    },
];

/// Rows of the type that `like` has.
fn rows<T: Clone + Default + 'static>(
    _like: &ModelRc<T>,
    range: std::ops::Range<i32>,
    set: impl Fn(&mut T, i32),
) -> ModelRc<T> {
    ModelRc::new(VecModel::from_iter(range.map(|at| {
        let mut row = T::default();
        set(&mut row, at);
        row
    })))
}

/// The rows that Rust gives for a view: those in view and two more.
fn drawn(first: i32, rows: i32) -> std::ops::Range<i32> {
    first..COUNT.min(first + rows + 2)
}

fn moved(from: i32, step: i32) -> i32 {
    from.saturating_add(step).clamp(0, COUNT - 1)
}

fn up(weak: &Weak<AppWindow>) -> AppWindow {
    weak.upgrade().unwrap_or_else(|| unreachable!("a window"))
}

fn detail(window: &AppWindow, detail: i32) {
    window.set_workspace(WorkspaceView::Analyze);
    window.global::<EncoderDecisions>().set_shown(false);
    let analysis = window.global::<Analysis>();
    analysis.set_navigator_open(false);
    analysis.set_inspector_open(true);
    analysis.set_inspect_detail(detail);
}

fn elements(window: &AppWindow) {
    detail(window, 0);
    let analysis = window.global::<Analysis>();
    analysis.set_navigator_open(true);
    let weak = window.as_weak();
    analysis.on_view_rows(move |first, count| {
        let window = up(&weak);
        let analysis = window.global::<Analysis>();
        analysis.set_rows(rows(
            &analysis.get_rows(),
            drawn(first, count),
            |row, at| {
                row.loaded = true;
                row.title = format!("Element {at}").into();
            },
        ));
    });
    let weak = window.as_weak();
    analysis.on_move(move |step| {
        let window = up(&weak);
        let analysis = window.global::<Analysis>();
        let step = match step {
            NavStep::Up => -1,
            NavStep::Down => 1,
            NavStep::Home => -COUNT,
            NavStep::End => COUNT,
            _ => 0,
        };
        analysis.set_selected_row(moved(analysis.get_selected_row(), step));
    });
    let weak = window.as_weak();
    analysis.on_row_clicked(move |slot| {
        let window = up(&weak);
        let analysis = window.global::<Analysis>();
        analysis.set_selected_row(analysis.get_top_row() + slot);
    });
    analysis.set_total_rows(COUNT);
}

fn regions(window: &AppWindow) {
    detail(window, 0);
    let view = window.global::<BlockOverlay>();
    view.set_mode(1);
    view.set_list_open(true);
    view.set_rows(rows(&view.get_rows(), 0..COUNT, |row, at| {
        row.label = format!("Region {at}").into();
    }));
    let weak = window.as_weak();
    view.on_move(move |step| {
        let window = up(&weak);
        let view = window.global::<BlockOverlay>();
        view.set_selected_row(moved(view.get_selected_row(), step));
    });
    let weak = window.as_weak();
    view.on_select(move |row| {
        up(&weak).global::<BlockOverlay>().set_selected_row(row);
    });
}

fn coefficients(window: &AppWindow) {
    detail(window, 0);
    window.global::<BlockOverlay>().set_mode(2);
    window.global::<BlockOverlay>().set_list_open(false);
    let view = window.global::<CoefficientView>();
    view.set_has_transform(true);
    view.set_active(true);
    view.set_rows(rows(&view.get_rows(), 0..COUNT, |row, at| {
        row.scan = at.to_string().into();
    }));
    let weak = window.as_weak();
    view.on_move(move |step| {
        let window = up(&weak);
        let view = window.global::<CoefficientView>();
        view.set_selected(moved(view.get_selected(), step));
    });
    let weak = window.as_weak();
    view.on_select(move |row| {
        up(&weak).global::<CoefficientView>().set_selected(row);
    });
}

fn layers(window: &AppWindow) {
    detail(window, 3);
    let view = window.global::<Layers>();
    view.set_shown(true);
    view.set_rows(rows(&view.get_rows(), 0..COUNT, |row, at| {
        row.label = format!("Record {at}").into();
        row.value = "Observed OBUs 1".into();
    }));
    let weak = window.as_weak();
    view.on_move(move |step| {
        let window = up(&weak);
        let view = window.global::<Layers>();
        view.set_selected(moved(view.get_selected(), step));
    });
    let weak = window.as_weak();
    view.on_select(move |row| {
        up(&weak).global::<Layers>().set_selected(row);
    });
}

fn symbols(window: &AppWindow) {
    detail(window, 7);
    let view = window.global::<EntropyView>();
    view.set_has_capture(true);
    view.set_rows(rows(&view.get_rows(), 0..COUNT, |row, at| {
        row.accessible = format!("Symbol {at}").into();
    }));
    let weak = window.as_weak();
    view.on_move(move |step| {
        let window = up(&weak);
        let view = window.global::<EntropyView>();
        view.set_selected(moved(view.get_selected(), step));
    });
    let weak = window.as_weak();
    view.on_pick(move |row| {
        up(&weak).global::<EntropyView>().set_selected(row);
    });
}

fn pairs(window: &AppWindow) {
    window.set_workspace(WorkspaceView::Compare);
    window.global::<Comparison>().set_state(CompareState::Ready);
    let view = window.global::<QualityMetrics>();
    let weak = window.as_weak();
    view.on_view(move |first, count| {
        let window = up(&weak);
        let view = window.global::<QualityMetrics>();
        view.set_first_frame(first);
        view.set_frames(rows(&view.get_frames(), drawn(first, count), |row, at| {
            row.label = format!("Pair {at}").into();
        }));
    });
    let weak = window.as_weak();
    view.on_move(move |step| {
        let window = up(&weak);
        let view = window.global::<QualityMetrics>();
        view.set_selected(moved(view.get_selected(), step));
    });
    let weak = window.as_weak();
    view.on_select(move |row| {
        up(&weak).global::<QualityMetrics>().set_selected(row);
    });
    view.set_total(COUNT);
}

fn change_decisions(window: &AppWindow, list: i32, change: impl Fn(&mut DecisionRows)) {
    let view = window.global::<EncoderDecisions>();
    let mut rows = match list {
        0 => view.get_codings(),
        1 => view.get_superblocks(),
        _ => view.get_events(),
    };
    change(&mut rows);
    match list {
        0 => view.set_codings(rows),
        1 => view.set_superblocks(rows),
        _ => view.set_events(rows),
    }
}

fn decisions(window: &AppWindow) {
    detail(window, 0);
    let view = window.global::<EncoderDecisions>();
    view.set_attached(true);
    let weak = window.as_weak();
    view.on_view(move |list, first, count| {
        change_decisions(&up(&weak), list, |table| {
            table.first = first;
            table.rows = rows(&table.rows, drawn(first, count), |row, at| {
                row.label = format!("Row {at}").into();
            });
        });
    });
    let weak = window.as_weak();
    view.on_move(move |list, step| {
        change_decisions(&up(&weak), list, |table| {
            table.selected = moved(table.selected, step);
        });
    });
    let weak = window.as_weak();
    view.on_select(move |list, row| {
        change_decisions(&up(&weak), list, |table| table.selected = row);
    });
    for list in 0..3 {
        change_decisions(window, list, |table| table.total = COUNT);
    }
    view.set_shown(true);
}

/// The middle of an item in the window.
fn middle(item: &ItemRc) -> slint::LogicalPosition {
    let at = item.map_to_native_window(item.geometry().center());
    slint::LogicalPosition::new(at.x, at.y)
}

/// Turns the wheel down by a distance over an item.
fn wheel(window: &AppWindow, item: &ItemRc, distance: f32) {
    window
        .window()
        .dispatch_event(WindowEvent::PointerScrolled {
            position: middle(item),
            delta_x: 0.0,
            delta_y: -distance,
        });
}

/// The top and the bottom of an item in the window.
fn span(item: &ItemRc) -> (f32, f32) {
    let rect = item.geometry();
    (
        item.map_to_native_window(rect.origin).y,
        item.map_to_native_window(rect.max()).y,
    )
}

fn named(item: &ItemRc, label: &str) -> bool {
    item.accessible_string_property(AccessibleStringProperty::Label)
        .as_deref()
        == Some(label)
}

fn find(window: &AppWindow, wanted: &dyn Fn(&ItemRc) -> bool) -> Option<ItemRc> {
    fn visit(item: &ItemRc, wanted: &dyn Fn(&ItemRc) -> bool) -> Option<ItemRc> {
        if wanted(item) {
            return Some(item.clone());
        }
        let mut child = item.first_child();
        while let Some(node) = child {
            if let Some(found) = visit(&node, wanted) {
                return Some(found);
            }
            child = node.next_sibling();
        }
        None
    }
    roots(window).iter().find_map(|root| visit(root, wanted))
}

/// The window and its popups: the decisions inspector is a popup.
fn roots(window: &AppWindow) -> Vec<ItemRc> {
    let inner = WindowInner::from_pub(window.window());
    let popups = inner.active_popups();
    let popups = popups.iter().map(|popup| popup.component.clone());
    popups
        .chain([inner.component()])
        .map(ItemRc::new_root)
        .collect()
}

fn focused(window: &AppWindow, label: &str) -> bool {
    let inner = WindowInner::from_pub(window.window());
    let focus = inner.focus_item.borrow().upgrade();
    focus.is_some_and(|focus| {
        roots(window)
            .iter()
            .any(|root| accessibility::contains_focus(root, &focus, Some(label)))
    })
}

/// The rows of `table` that show whole, by position, with their items.
fn whole_rows(window: &AppWindow, table: &Table) -> Vec<(i32, ItemRc)> {
    fn collect(item: &ItemRc, view: (f32, f32), out: &mut Vec<(i32, ItemRc)>) {
        let (top, bottom) = span(item);
        if item.accessible_role() == AccessibleRole::ListItem
            && top >= view.0 - 0.5
            && bottom <= view.1 + 0.5
            && let Some(at) = item
                .accessible_string_property(AccessibleStringProperty::ItemIndex)
                .and_then(|at| at.parse().ok())
        {
            out.push((at, item.clone()));
        }
        let mut child = item.first_child();
        while let Some(node) = child {
            collect(&node, view, out);
            child = node.next_sibling();
        }
    }
    let list = find(window, &|item| {
        item.accessible_role() == AccessibleRole::List && named(item, table.label)
    });
    let list = list.unwrap_or_else(|| unreachable!("no list {:?}", table.label));
    let mut out = Vec::new();
    collect(&list, span(&list), &mut out);
    out
}

fn sized(platform: &MinimalSoftwareWindow, window: &AppWindow, size: (u32, u32)) {
    window.window().set_size(PhysicalSize::new(size.0, size.1));
    for _ in 0..3 {
        render_once(platform, window);
    }
}

pub(super) fn check(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let _ = setup_open_inspect(window);
    for table in &TABLES {
        let label = table.label;
        (table.fill)(window);
        sized(platform, window, (460, 540));
        // The narrow Analyze layout mounts one pane at a time.
        if let Some(pane) = find(window, &|item| {
            item.accessible_role() == AccessibleRole::Tab && named(item, table.pane)
        }) {
            pane.accessible_action(&AccessibilityAction::Default);
            sized(platform, window, (460, 540));
        }
        let compact = whole_rows(window, table).len();
        assert!(compact >= 3, "{label}: {compact} rows at 460x540");
        sized(platform, window, (1320, 700));
        let short = whole_rows(window, table).len();
        sized(platform, window, (1320, 1300));
        let tall = whole_rows(window, table);
        assert!(
            tall.len() >= short + 5,
            "{label}: {short} rows at 700 px, {} rows at 1300 px",
            tall.len()
        );

        // A row, as assistive technology and a click choose it.
        let (at, row) = &tall[2];
        row.accessible_action(&AccessibilityAction::Default);
        render_once(platform, window);
        assert_eq!((table.selected)(window), *at, "{label}");

        // One Tab stop takes the keys.
        let reached = (0..80).any(|_| {
            press(window, Key::Tab);
            focused(window, label)
        });
        assert!(reached, "{label}: no Tab stop");
        press(window, Key::DownArrow);
        assert_eq!((table.selected)(window), at + 1, "{label}");
        press(window, Key::End);
        sized(platform, window, (1320, 1300));
        assert_eq!((table.selected)(window), COUNT - 1, "{label}");
        let last = whole_rows(window, table);
        assert_eq!(last.last().map(|row| row.0), Some(COUNT - 1), "{label}");
        assert_eq!(last.len(), tall.len(), "{label}");
        press(window, Key::Home);
        render_once(platform, window);
        render_once(platform, window);
        let top = whole_rows(window, table);
        assert_eq!(top[0].0, 0, "{label}");

        // A click finds its row while the first row is cut.
        wheel(window, &top[2].1, 10.0);
        sized(platform, window, (1320, 1300));
        let (at, row) = whole_rows(window, table).swap_remove(2);
        assert_eq!(at, 3, "{label}: no cut row");
        click_at(window, middle(&row));
        sized(platform, window, (1320, 1300));
        assert_eq!((table.selected)(window), at, "{label}");
        press(window, Key::Home);
        sized(platform, window, (1320, 1300));

        let top = whole_rows(window, table);
        wheel(window, &top[2].1, 120.0);
        sized(platform, window, (1320, 1300));
        assert!(whole_rows(window, table)[0].0 > 0, "{label}: no wheel");
        assert_eq!((table.selected)(window), 0, "{label}");
    }
    ends(platform, window);
    places(platform, window);
    bytes(platform, window);
    window.global::<EncoderDecisions>().set_shown(false);
    window.global::<BlockOverlay>().set_mode(0);
    large_file(platform, window);
}

/// At its end a list stays where it is, and small wheel steps move the panel
/// around it.
fn ends(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let table = &TABLES[3];
    let list = || {
        let list = find(window, &|item| {
            item.accessible_role() == AccessibleRole::List && named(item, table.label)
        });
        span(&list.unwrap_or_else(|| unreachable!("no records"))).0
    };
    for count in [2, COUNT] {
        detail(window, 0);
        sized(platform, window, (460, 540));
        layers(window);
        let view = window.global::<Layers>();
        view.set_rows(rows(&view.get_rows(), 0..count, |row, _| {
            row.context = "One line\n".repeat(20).into();
        }));
        view.set_selected(count - 1);
        sized(platform, window, (460, 540));
        let first = || {
            let (at, row) = whole_rows(window, table).swap_remove(0);
            (at, span(&row).0 - list(), row)
        };
        let (top, (at, offset, _)) = (list(), first());
        for _ in 0..4 {
            wheel(window, &first().2, 10.0);
            sized(platform, window, (460, 540));
            let now = first();
            assert_eq!(now.0, at, "{count} records");
            assert!((now.1 - offset).abs() < 0.1, "{count} records: {}", now.1);
        }
        assert!(list() < top - 30.0, "{count} records: the panel stays");
    }
}

/// The rows in view belong to the document: they come back with it and with
/// the pane, also when the selection is not among them.
fn places(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let table = &TABLES[0];
    elements(window);
    let size = (1320, 700);
    sized(platform, window, size);
    let analysis = window.global::<Analysis>();
    // The first row, the selection and the rows of a document.
    for (first, selected, total) in [(50, 3, 200), (50, 180, 190), (0, 60, 100), (50, 3, 200)] {
        analysis.set_total_rows(total);
        analysis.set_top_row(first);
        analysis.set_selected_row(selected);
        sized(platform, window, size);
        let shown = || (analysis.get_top_row(), whole_rows(window, table)[0].0);
        assert_eq!(shown(), (first, first), "selection {selected}");
        analysis.set_navigator_open(false);
        sized(platform, window, size);
        analysis.set_navigator_open(true);
        sized(platform, window, size);
        assert_eq!(shown(), (first, first), "selection {selected}");
    }
    // A taller window shows the last rows earlier. The place comes back with
    // the old height, for a place of the document and for one of the user.
    let list = || {
        find(window, &|item| {
            item.accessible_role() == AccessibleRole::List && named(item, table.label)
        })
        .unwrap_or_else(|| unreachable!("no elements"))
    };
    wheel(window, &list(), 1e5);
    sized(platform, window, size);
    let end = analysis.get_top_row();
    let there_and_back = |what: &str| {
        sized(platform, window, (1320, 1300));
        assert!(
            analysis.get_top_row() < end,
            "{what}: the end stays in view"
        );
        sized(platform, window, size);
        assert_eq!(analysis.get_top_row(), end, "{what}");
    };
    there_and_back("a scroll");
    analysis.set_top_row(0);
    sized(platform, window, size);
    analysis.set_top_row(end);
    sized(platform, window, size);
    there_and_back("a document");
    // The next document can have the same numbers. The place of the first one
    // is not for it.
    sized(platform, window, (1320, 1300));
    let top = analysis.get_top_row();
    analysis.set_document_id(analysis.get_document_id() + 1);
    sized(platform, window, (1320, 1300));
    sized(platform, window, size);
    assert_eq!(analysis.get_top_row(), top, "the next document");
}

/// The byte view tells Rust the lines that fit.
fn bytes(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    detail(window, 0);
    let analysis = window.global::<Analysis>();
    let lines = Rc::new(RefCell::new(0));
    let first = Rc::new(RefCell::new(0));
    analysis.on_view_bytes({
        let (lines, first) = (lines.clone(), first.clone());
        move |at, count| (*first.borrow_mut(), *lines.borrow_mut()) = (at, count)
    });
    analysis.set_bytes_shown(true);
    analysis.set_total_byte_lines(COUNT);
    analysis.set_byte_lines(rows(&analysis.get_byte_lines(), 0..COUNT, |_, _| {}));
    let fit = |height| {
        sized(platform, window, (1320, height));
        *lines.borrow()
    };
    let (short, tall) = (fit(700), fit(1300));
    assert!(
        short >= 5 && tall >= short + 5,
        "{short} lines, {tall} lines"
    );
    let view = find(window, &|item| {
        item.accessible_role() == AccessibleRole::TextInput && named(item, "Bytes")
    });
    wheel(
        window,
        &view.unwrap_or_else(|| unreachable!("no byte view")),
        120.0,
    );
    assert!(*first.borrow() > 0, "no wheel over the bytes");
    // Rust shows a byte of the last line: the view stays full.
    analysis.set_first_byte_line(COUNT - 1);
    sized(platform, window, (1320, 1300));
    let first = *first.borrow();
    assert!(
        (COUNT - tall - 1..=COUNT - tall).contains(&first),
        "{first}"
    );
    assert_eq!(analysis.get_first_byte_line(), first);
    // `f32` cannot hold each number of these lines.
    for total in [(1 << 24) + 101, (1 << 24) + 102] {
        analysis.set_total_byte_lines(total);
        analysis.set_first_byte_line(total - 1);
        sized(platform, window, (1320, 1300));
        assert_eq!(analysis.get_first_byte_line(), first + total - COUNT);
    }
    analysis.set_bytes_shown(false);
}

/// The bytes of a file with more lines than Slint can count.
const LARGE: u64 = (1 << 40) + 5;

/// What the engine says of a file of [`LARGE`] zeros.
fn large_file_answer(command: &Command) -> Option<Event> {
    Some(match *command {
        Command::AnalysisOpenProgressive { document, .. } => Event::AnalysisOpened {
            file: None,
            document,
            summary: Box::new(DocumentSummary {
                digest: None,
                fingerprint: SourceFingerprint {
                    len: LARGE,
                    modified: None,
                },
                framing: Framing::AnnexB,
                ivf_header: None,
                elements: 1,
                packets: 0,
                obus: 1,
                unparsed: 0,
                obu_types: Vec::new(),
                layers: Vec::new(),
                outcome: ScanOutcome::Complete,
            }),
        },
        Command::AnalysisBytes {
            document,
            offset,
            len,
        } => Event::AnalysisBytes {
            document,
            offset,
            bytes: vec![0; len as usize],
        },
        _ => return None,
    })
}

/// The byte view reaches each line of a very large file.
fn large_file(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    const LAST_LINE: u64 = LARGE - 5;
    let model = Rc::new(RefCell::new(Model::new()));
    let send = {
        let (model, weak) = (model.clone(), window.as_weak());
        move |input| {
            let mut effects = model.borrow_mut().input(input);
            while let Some(effect) = effects.pop() {
                let Some(event) = large_file_answer(&effect.command) else {
                    continue;
                };
                effects.extend(model.borrow_mut().event(effect.request_id, event));
            }
            studio_app::render_analysis(&up(&weak), &model.borrow());
        }
    };
    studio_app::bind_analysis(window, send.clone());
    send(AnalysisInput::Open(vec![PathBuf::from("/media/large.obu")]));
    send(AnalysisInput::SetInspectorOpen(true));
    send(AnalysisInput::SetInspectBytesOpen(true));
    send(AnalysisInput::ResizeInspector(1000));
    let settle = || sized(platform, window, (1320, 700));
    settle();
    let analysis = window.global::<Analysis>();
    let id = model
        .borrow()
        .shown()
        .map(studio_app::analysis::Document::id);
    assert_eq!(u64::try_from(analysis.get_document_id()).ok(), id);
    let line = |at: u64| format!("{at:08X}");
    // The first line in view, which the window and the model must agree on.
    let top = || {
        settle();
        let offset = model.borrow().shown().map_or(0, |doc| doc.bytes().offset);
        let lines = analysis.get_byte_lines();
        let first = lines.row_data(0).map_or_default(|l| l.offset.to_string());
        assert_eq!(first, line(offset));
        offset
    };
    let bottom = || {
        settle();
        let lines = analysis.get_byte_lines();
        let last = lines.row_data(lines.row_count() - 1);
        last.map_or_default(|l| (l.offset.to_string(), l.cells.row_count()))
    };
    let view = find(window, &|item| {
        item.accessible_role() == AccessibleRole::TextInput && named(item, "Bytes")
    })
    .unwrap_or_else(|| unreachable!("no byte view"));
    let bar = |share: f32| {
        let rect = view.geometry();
        let origin = view.map_to_native_window(rect.origin);
        click_at(
            window,
            LogicalPosition::new(
                origin.x + rect.width() - 3.0,
                origin.y + 1.0 + share * (rect.height() - 2.0),
            ),
        );
    };

    bar(1.0);
    assert_eq!(bottom(), (line(LAST_LINE), 5), "the end of the scrollbar");
    bar(0.5);
    let half = top();
    assert!(half.abs_diff(LARGE / 2) < LARGE / 50, "{half}");
    bar(0.0);
    assert_eq!(top(), 0, "the start of the scrollbar");
    // The scrollbar leaves no cut line, so 14 px more stay in the first one.
    wheel(window, &view, 5.0);
    bar(0.0);
    wheel(window, &view, 14.0);
    assert_eq!(top(), 0, "a cut line at the start");

    send(AnalysisInput::Cursor(Step::End));
    assert_eq!(bottom(), (line(LAST_LINE), 5), "End");
    assert!(analysis.get_cursor_row() > 0);
    send(AnalysisInput::Cursor(Step::Home));
    assert_eq!((top(), analysis.get_cursor_row()), (0, 0), "Home");

    // Each place where the view gets another part of the lines.
    for part in [1, 2, 3, 8192] {
        let edge = part * (1 << 22) * LINE_BYTES;
        send(AnalysisInput::GoTo(edge.to_string()));
        assert_eq!(top(), edge);
        for (lines, wanted) in [(-3_i8, edge - 3 * LINE_BYTES), (4, edge + LINE_BYTES)] {
            wheel(window, &view, f32::from(lines) * 18.0);
            assert_eq!(top(), wanted, "{lines} lines at {edge}");
        }
        // A smooth wheel moves by pixels there too: 16 px stay in one line.
        wheel(window, &view, -18.0);
        assert_eq!(top(), edge);
        for up in [-2.0, -14.0] {
            wheel(window, &view, up);
            assert_eq!(top(), edge - LINE_BYTES, "{up} px at {edge}");
        }
    }
}
