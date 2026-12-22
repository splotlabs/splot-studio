// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use studio_domain::analysis::SourceDigest;
use studio_domain::compare::{
    AlignmentBasis, Clock, ComparisonSetup, DifferenceHeader, PairHeader, SideFacts, SideRefusal,
};
use studio_domain::job::{SourceFingerprint, WirePath};
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::{ColorBasis, ColorMatrix, PictureOptions};

use super::*;

const AREA: Input = Input::Resized {
    width: 716,
    height: 403,
    gap: 4,
};

fn stream(name: &str) -> StreamInput {
    StreamInput {
        path: WirePath::Utf8(format!("/media/{name}")),
        selection: LayerDecodeSelection::Default,
        encode: None,
    }
}

fn domain(width: u32, height: u32, bit_depth: u8) -> SampleDomain {
    SampleDomain {
        width,
        height,
        bit_depth,
        chroma: ChromaLayout::Yuv420,
        primaries: None,
        transfer: None,
        matrix: None,
        full_range: None,
        chroma_position: None,
        film_grain: false,
    }
}

fn facts(len: u64, outputs: u64, domain: SampleDomain) -> SideFacts {
    SideFacts {
        file: None,
        y4m_header_proof: None,
        fingerprint: SourceFingerprint {
            len,
            modified: Some((1_800_000_000, 0)),
        },
        digest: Some(SourceDigest {
            sha256: format!("{len:064x}"),
            bytes: len,
        }),
        outputs: Some(outputs),
        domain: Some(domain),
        clock: Clock::Absent,
        operating_points: Vec::new(),
    }
}

/// The session of `setup`, read as the engine reads it: the facts name
/// the file that each read opened. Here each path is that canonical path.
fn read(setup: ComparisonSetup, codec: String, a: SideFacts, b: SideFacts) -> ComparisonSession {
    let file = |side| setup.describe(side).ok().map(|input| input.path().clone());
    let (a, b) = (
        SideFacts {
            file: file(Side::A),
            ..a
        },
        SideFacts {
            file: file(Side::B),
            ..b
        },
    );
    ComparisonSession::resolve(setup, codec, a, b)
        .unwrap_or_else(|refusal| unreachable!("{refusal}"))
}

/// Side A has 4 outputs and side B has 5. Output `n` of side A matches
/// output `n + offset` of side B.
fn session(offset: i64, a: SampleDomain, b: SampleDomain) -> ComparisonSession {
    let mut setup = ComparisonSetup::new(Reference::Stream(stream("a.ivf")), stream("b.ivf"));
    setup.basis = AlignmentBasis::AssumedOffset { offset };
    read(setup, "rev".into(), facts(700, 4, a), facts(900, 5, b))
}

fn alike(offset: i64) -> ComparisonSession {
    session(offset, domain(64, 48, 10), domain(64, 48, 10))
}

/// The area of a shown comparison, with the effects of its first sync.
fn shown(session: &ComparisonSession) -> (Pictures, Vec<Effect>) {
    let mut pictures = Pictures::default();
    assert_eq!(pictures.input(AREA), []);
    let effects = pictures.sync(Some(session), true, &ChangedFiles::default());
    (pictures, effects)
}

#[derive(Debug, Clone, Copy)]
struct Asked {
    generation: u64,
    a: Option<u64>,
    b: Option<u64>,
    surface: PictureSurface,
    content: PairContent,
    view: PictureView,
    size: PictureBox,
    grain: GrainPolicy,
}

/// The newest picture request in `effects`. A request names document 1 for
/// side A and document 2 for side B.
fn asked(effects: &[Effect]) -> Asked {
    let request = effects.iter().rev().find_map(|effect| match effect {
        Effect::Send(
            id,
            Command::ComparePictures {
                generation,
                a,
                b,
                grain,
                surface,
                content,
                view,
                size,
            },
        ) => {
            assert_eq!(id, generation);
            for (side, document) in [(a, 1), (b, 2)] {
                assert!(side.as_ref().is_none_or(|output| matches!(
                    output.target,
                    PictureTarget::Document { document: id, .. } if id == document
                )));
            }
            Some(Asked {
                generation: *generation,
                a: a.as_ref().map(|output| output.ordinal),
                b: b.as_ref().map(|output| output.ordinal),
                surface: *surface,
                content: *content,
                view: *view,
                size: *size,
                grain: *grain,
            })
        }
        _ => None,
    });
    request.unwrap_or_else(|| unreachable!("no picture request in {effects:?}"))
}

/// Whether `effects` ask the engine for no picture and no sample.
fn sends_nothing(effects: &[Effect]) -> bool {
    effects
        .iter()
        .all(|effect| matches!(effect, Effect::Send(_, Command::StopPlayback)))
}

/// The picture size and view the engine gives a `frame` for a request.
fn rendered(asked: &Asked, frame: (u32, u32)) -> (u16, u16, PictureView) {
    let factor = match asked.view {
        PictureView::Zoom { factor, .. } => u32::from(factor),
        _ => 1,
    };
    let fit = |frame: u32, pixels: u16| {
        u16::try_from(frame.min(u32::from(pixels) / factor)).unwrap_or(u16::MAX)
    };
    (
        fit(frame.0, asked.size.width),
        fit(frame.1, asked.size.height),
        asked.view,
    )
}

fn side(asked: &Asked, ordinal: u64, frame: (u32, u32)) -> Box<PictureHeader> {
    let (width, height, view) = rendered(asked, frame);
    Box::new(PictureHeader {
        planar: false,
        generation: asked.generation,
        origin: PictureOrigin::Document,
        output: None,
        options: PictureOptions {
            surface: asked.surface,
            grain: asked.grain,
        },
        document_info: None,
        frame: ordinal,
        time: None,
        frame_count: None,
        width,
        height,
        frame_width: frame.0,
        frame_height: frame.1,
        view,
        basis: ColorBasis {
            matrix: ColorMatrix::Bt709,
            assumed: true,
        },
    })
}

/// The answer the engine gives a request for sides of `frame` samples.
fn answer(asked: &Asked, frame: (u32, u32)) -> PairPictures {
    let mut header = PairHeader {
        generation: asked.generation,
        row: None,
        a: None,
        b: None,
        difference: None,
        refused: [None, None],
    };
    match asked.content {
        PairContent::Sides => {
            header.a = asked.a.map(|ordinal| side(asked, ordinal, frame));
            header.b = asked.b.map(|ordinal| side(asked, ordinal, frame));
        }
        PairContent::Difference { display } => {
            let (width, height, view) = rendered(asked, frame);
            header.difference = Some(DifferenceHeader {
                plane: plane(asked.surface),
                bit_depth: 10,
                display,
                width,
                height,
                frame_width: frame.0,
                frame_height: frame.1,
                view,
            });
        }
    }
    built(header)
}

fn built(header: PairHeader) -> PairPictures {
    let bytes = header
        .payload_lens()
        .map_or(0, |lens| lens.iter().sum::<u32>() as usize);
    PairPictures::new(header.generation, header, &vec![0; bytes])
        .unwrap_or_else(|| unreachable!("an invalid header"))
}

const FRAME: (u32, u32) = (64, 48);

/// Shows the row that `effects` asks for.
fn show(pictures: &mut Pictures, effects: &[Effect]) -> Vec<Effect> {
    let request = asked(effects);
    pictures.pictures(answer(&request, FRAME))
}

fn mode(mode: Mode, pictures: &Pictures) -> Input {
    let index = pictures.modes().iter().position(|m| *m == mode);
    Input::Mode(index.unwrap_or_else(|| unreachable!("{mode:?} is not offered")))
}

/// The sample request in `effects`: its generation, the outputs of side A
/// and side B, the coordinate and whether it asks for the difference.
fn sample_asked(effects: &[Effect]) -> (u64, [Option<u64>; 2], SamplePoint, bool) {
    let [
        Effect::Send(
            id,
            Command::CompareSample {
                generation,
                a,
                b,
                point,
                difference,
                ..
            },
        ),
    ] = effects
    else {
        unreachable!("no single sample request in {effects:?}")
    };
    assert_eq!(id, generation);
    let ordinals = [a, b].map(|side| side.as_ref().map(|output| output.ordinal));
    (*generation, ordinals, *point, *difference)
}

#[test]
fn a_row_asks_for_the_outputs_that_the_mapping_pairs() {
    let session = alike(2);
    let (mut pictures, effects) = shown(&session);
    assert_eq!(pictures.rows(), 6);
    // Row 0: side B has two outputs before the first pair.
    let first = asked(&effects);
    assert_eq!((first.a, first.b), (None, Some(0)));
    assert_eq!(first.content, PairContent::Sides);
    assert_eq!(first.view, PictureView::Fit);
    assert_eq!((first.size.width, first.size.height), (716, 403));
    assert_eq!(view(&pictures).stage, Stage::Loading);
    assert_eq!(show(&mut pictures, &effects), []);
    let shown = view(&pictures);
    assert_eq!(shown.stage, Stage::Picture);
    assert!(shown.row_unmatched);
    assert_eq!(shown.row_text, "Row 1 of 6");
    assert_eq!(shown.panes[0].label, "Side B · output 0");

    // The shared position names the outputs, not the row number.
    let pair = Position {
        a: Some(1),
        b: Some(3),
    };
    let (found, effects) = pictures.seek(pair);
    assert!(found);
    assert_eq!(pictures.position(), Some(pair));
    let request = asked(&effects);
    assert_eq!((request.a, request.b), (Some(1), Some(3)));
    // A position that the alignment does not hold changes nothing.
    let wrong = Position {
        a: Some(1),
        b: Some(1),
    };
    assert_eq!(pictures.seek(wrong), (false, Vec::new()));
    assert_eq!(pictures.position(), Some(pair));
    // The last row: only side A.
    let effects = pictures.input(Input::Step(99));
    let last = asked(&effects);
    assert_eq!((last.a, last.b), (Some(3), None));
    assert_eq!(pictures.input(Input::Step(1)), []);
}

#[test]
fn delayed_and_reordered_answers_never_show_another_row() {
    let session = alike(0);
    let (mut pictures, first) = shown(&session);
    // Three moves before any answer: rows 1, 2 and 3.
    let second = pictures.input(Input::Step(1));
    let third = pictures.input(Input::Step(1));
    let fourth = pictures.input(Input::Seek(3));
    let requests = [&first, &second, &third, &fourth].map(|effects| asked(effects));
    assert!(
        requests
            .windows(2)
            .all(|w| w[0].generation < w[1].generation)
    );
    assert_eq!(requests.map(|r| r.b), [Some(0), Some(1), Some(2), Some(3)]);

    // The answers of the replaced requests arrive late and out of order.
    for stale in [2, 0, 1] {
        assert_eq!(pictures.pictures(answer(&requests[stale], FRAME)), []);
        assert_eq!(view(&pictures).stage, Stage::Loading);
        assert_eq!(pictures.picture_bytes(), 0);
    }
    // An answer with the newest generation and the outputs of another row.
    let wrong = Asked {
        a: Some(2),
        b: Some(2),
        ..requests[3]
    };
    assert_eq!(pictures.pictures(answer(&wrong, FRAME)), []);
    let refused = view(&pictures);
    assert_eq!(refused.stage, Stage::Unavailable);
    assert!(
        refused.message.contains("did not name"),
        "{}",
        refused.message
    );
    assert_eq!(pictures.picture_bytes(), 0);

    // The row is asked for again after a step away and back.
    pictures.input(Input::Step(-1));
    let again = pictures.input(Input::Step(1));
    assert_eq!(show(&mut pictures, &again), []);
    let shown = view(&pictures);
    assert_eq!((shown.stage, shown.message.as_str()), (Stage::Picture, ""));
    // In the single view the first pane is the shown side: side B.
    assert_eq!(shown.panes[0].label, "Side B · output 3");
    // A late copy of an old answer changes nothing.
    assert_eq!(pictures.pictures(answer(&requests[1], FRAME)), []);
    assert_eq!(view(&pictures).panes[0].label, "Side B · output 3");
}

#[test]
fn the_row_before_stays_labelled_as_itself_while_the_next_row_is_decoded() {
    let session = alike(0);
    let (mut pictures, effects) = shown(&session);
    show(&mut pictures, &effects);
    let next = pictures.input(Input::Step(1));
    let waiting = view(&pictures);
    // No flicker: the pictures of row 1 stay, with their own outputs.
    assert_eq!(waiting.stage, Stage::Picture);
    assert_eq!(waiting.row_text, "Row 2 of 5");
    assert_eq!(waiting.panes[0].label, "Side B · output 0");
    assert!(waiting.message.contains("decodes"), "{}", waiting.message);
    assert!(waiting.spoken.contains("output 0") && waiting.spoken.contains("decodes"));
    pictures.progress(asked(&next).generation, PictureStage::Replay, 1, Some(2));
    assert!(view(&pictures).message.contains("1 of 2"));
    // Progress of a replaced request is not shown.
    pictures.progress(asked(&effects).generation, PictureStage::Replay, 7, Some(9));
    assert!(!view(&pictures).message.contains("7 of 9"));
    show(&mut pictures, &next);
    let arrived = view(&pictures);
    assert_eq!((arrived.message.as_str(), arrived.row), ("", 1));
    assert_eq!(arrived.panes[0].label, "Side B · output 1");
}

#[test]
fn toggle_hold_and_wipe_use_the_one_answer_on_screen() {
    let session = alike(0);
    let (mut pictures, effects) = shown(&session);
    show(&mut pictures, &effects);
    let bytes = pictures.picture_bytes();
    assert_eq!(bytes, 2 * 64 * 48 * 3);

    // The single view switches between the two pictures of one answer.
    assert!(view(&pictures).showing_b);
    assert_eq!(pictures.input(Input::Show(Side::A)), []);
    assert_eq!(view(&pictures).panes[0].label, "Side A · output 0");
    assert_eq!(pictures.input(Input::Hold(true)), []);
    assert_eq!(view(&pictures).panes[0].label, "Side B · output 0");
    assert_eq!(pictures.input(Input::Hold(false)), []);
    assert!(!view(&pictures).showing_b);
    assert_eq!(pictures.picture_bytes(), bytes);

    // The wipe has the same box as the single view: no new request.
    assert_eq!(pictures.input(mode(Mode::Wipe, &pictures)), []);
    let wipe = view(&pictures);
    assert_eq!(wipe.arrangement, Arrangement::Wipe);
    assert_eq!(wipe.panes[0].label, "Side A · output 0");
    assert_eq!(wipe.panes[1].label, "Side B · output 0");
    assert_eq!(pictures.input(Input::Wipe(250)), []);
    assert!((view(&pictures).wipe - 0.25).abs() < f32::EPSILON);
    assert_eq!(pictures.input(Input::Wipe(9_999)), []);
    assert!((view(&pictures).wipe - 1.0).abs() < f32::EPSILON);
    // Holding applies to the single view only.
    assert_eq!(pictures.input(Input::Hold(true)), []);
    assert_eq!(view(&pictures).panes[0].label, "Side A · output 0");

    // Side by side: each picture gets half of the area, in one request.
    let effects = pictures.input(mode(Mode::SideBySide, &pictures));
    let request = asked(&effects);
    assert_eq!((request.size.width, request.size.height), (356, 403));
    assert_eq!((request.a, request.b), (Some(0), Some(0)));
    show(&mut pictures, &effects);
    assert_eq!(view(&pictures).arrangement, Arrangement::Two);
}

#[test]
fn wide_compare_zoom_uses_the_physical_pane_and_covers_partial_samples() {
    let big = domain(1920, 1080, 10);
    let session = session(0, big, big);
    let (mut pictures, effects) = shown(&session);
    let frame = (1920, 1080);
    pictures.pictures(answer(&asked(&effects), frame));
    let resized = pictures.input(Input::Resized {
        width: 2727,
        height: 1175,
        gap: 4,
    });
    let fit = asked(&resized);
    assert_eq!((fit.size.width, fit.size.height), (2727, 1175));
    pictures.pictures(answer(&fit, frame));
    let native = asked(&pictures.input(Input::Zoom(1)));
    assert_eq!(native.view, PictureView::Native { x: 0, y: 0 });
    assert_eq!(rendered(&native, frame), (1920, 1080, native.view));
    pictures.pictures(answer(&native, frame));
    let fit = asked(&pictures.input(Input::Zoom(0)));
    pictures.pictures(answer(&fit, frame));
    let zoom = ZOOMS.iter().position(|zoom| *zoom == 8).unwrap_or_default();
    let request = asked(&pictures.input(Input::Zoom(zoom)));
    assert_eq!((request.size.width, request.size.height), (2728, 1176));
    assert_eq!(
        request.view,
        PictureView::Zoom {
            x: 789,
            y: 466,
            factor: 8
        }
    );
}

#[test]
fn zoom_and_pan_move_both_sides_in_one_request() {
    let big = domain(1920, 1080, 10);
    let session = session(0, big, big);
    let (mut pictures, effects) = shown(&session);
    let frame = (1920, 1080);
    pictures.pictures(answer(&asked(&effects), frame));
    let zoom = ZOOMS.iter().position(|zoom| *zoom == 2);
    let effects = pictures.input(Input::Zoom(zoom.unwrap_or(0)));
    let request = asked(&effects);
    let pending = view(&pictures);
    assert_eq!(pending.stage, Stage::Picture);
    assert!(!pending.current);
    assert_eq!(pending.message, "");
    // 716 x 403 pixels cover 358 x 202 samples, from the centre.
    assert_eq!(
        request.view,
        PictureView::Zoom {
            x: (1920 - 358) / 2,
            y: (1080 - 202) / 2,
            factor: 2
        }
    );
    pictures.pictures(answer(&request, frame));
    assert_eq!(view(&pictures).magnification, 2);

    // 33 pixels at 2:1 are 16 samples. The spare pixel waits for the next move.
    let effects = pictures.input(Input::Pan(33, -4));
    let moved = asked(&effects);
    assert_eq!(
        moved.view,
        PictureView::Zoom {
            x: 781 + 16,
            y: 439 - 2,
            factor: 2
        }
    );
    assert_eq!(pictures.input(Input::Pan(1, 0)), []);
    let effects = pictures.pictures(answer(&moved, frame));
    let presented = view(&pictures);
    assert_eq!(presented.presented.map(|p| p.0), Some(moved.generation));
    assert_eq!(presented.message, "");
    let request = asked(&effects);
    assert!(matches!(request.view, PictureView::Zoom { x: 798, .. }));
    // A duplicate from the previous position still cannot replace the next pair.
    assert_eq!(pictures.pictures(answer(&moved, frame)), []);
    // An answer whose sides have two origins is refused.
    let mut split = PairHeader {
        generation: request.generation,
        row: None,
        a: Some(side(&request, 0, frame)),
        b: Some(side(&request, 0, frame)),
        difference: None,
        refused: [None, None],
    };
    if let Some(b) = &mut split.b {
        b.view = PictureView::Zoom {
            x: 0,
            y: 0,
            factor: 2,
        };
    }
    pictures.pictures(built(split));
    let refused = view(&pictures);
    assert_eq!(refused.stage, Stage::Unavailable);
    assert!(
        refused.message.contains("one geometry"),
        "{}",
        refused.message
    );
    // The pan stops at the edge of the picture.
    let effects = pictures.input(Input::Pan(-1_000_000, -1_000_000));
    assert!(matches!(
        asked(&effects).view,
        PictureView::Zoom { x: 0, y: 0, .. }
    ));
}

#[test]
fn unmatched_rows_have_one_side_and_no_difference() {
    let session = alike(2);
    let (mut pictures, effects) = shown(&session);
    show(&mut pictures, &effects);
    // Row 0 has side B only. The wipe shows that one picture.
    assert_eq!(pictures.input(mode(Mode::Wipe, &pictures)), []);
    let one = view(&pictures);
    assert_eq!(one.arrangement, Arrangement::One);
    assert_eq!(one.panes[0].label, "Side B · output 0");
    // Side by side says which side is missing.
    let effects = pictures.input(mode(Mode::SideBySide, &pictures));
    show(&mut pictures, &effects);
    let two = view(&pictures);
    assert!(two.panes[0].pixels.is_none() && two.panes[1].pixels.is_some());
    assert_eq!(two.panes[0].label, "Side A has no picture in this row");

    // No difference is asked for a row with one side.
    let effects = pictures.input(mode(Mode::Difference, &pictures));
    assert!(sends_nothing(&effects), "{effects:?}");
    let gap = view(&pictures);
    assert_eq!(gap.stage, Stage::Unavailable);
    assert!(gap.message.contains("no difference"), "{}", gap.message);
    assert_eq!(gap.surfaces, ["Y plane", "U plane", "V plane"]);
    // A matched row has one.
    let effects = pictures.input(Input::Seek(2));
    let request = asked(&effects);
    assert_eq!((request.a, request.b), (Some(0), Some(2)));
    assert_eq!(request.surface, PictureSurface::Y);
    let display = DifferenceDisplay {
        signed: true,
        gain: 1,
    };
    assert_eq!(request.content, PairContent::Difference { display });
    show(&mut pictures, &effects);
    let difference = view(&pictures);
    assert_eq!(difference.panes[0].label, "A − B · Y luma · signed · ×1");
    assert!(
        difference
            .notes
            .iter()
            .any(|note| note.contains("not multiplied"))
    );
    // The amplification, the sign and the plane are part of the request.
    pictures.input(Input::Gain(3));
    pictures.input(Input::Signed(false));
    let request = asked(&pictures.input(Input::Surface(1)));
    let display = DifferenceDisplay {
        signed: false,
        gain: 8,
    };
    assert_eq!(request.content, PairContent::Difference { display });
    assert_eq!(request.surface, PictureSurface::U);
}

#[test]
fn a_difference_of_chroma_goes_to_luma_on_a_pair_without_chroma() {
    let (mut pictures, effects) = shown(&alike(0));
    show(&mut pictures, &effects);
    let effects = pictures.input(mode(Mode::Difference, &pictures));
    show(&mut pictures, &effects);
    let effects = pictures.input(Input::Surface(2));
    assert_eq!(asked(&effects).surface, PictureSurface::V);
    show(&mut pictures, &effects);
    // The next pair is exact too, but it has no chroma planes.
    let monochrome = SampleDomain {
        chroma: ChromaLayout::Monochrome,
        ..domain(64, 48, 10)
    };
    let mut setup = ComparisonSetup::new(Reference::Stream(stream("c.ivf")), stream("d.ivf"));
    setup.basis = AlignmentBasis::AssumedOffset { offset: 0 };
    let other = read(
        setup,
        "rev".into(),
        facts(700, 4, monochrome),
        facts(900, 5, monochrome),
    );
    let request = asked(&pictures.sync(Some(&other), true, &ChangedFiles::default()));
    assert!(matches!(request.content, PairContent::Difference { .. }));
    assert_eq!(request.surface, PictureSurface::Y);
    let shown = view(&pictures);
    assert!(shown.difference);
    assert_eq!((shown.surfaces, shown.surface), (vec!["Y plane"], 0));
}

#[test]
fn incompatible_sides_get_pictures_and_never_a_difference() {
    // Two depths at one size: sample values cannot be compared.
    let depths = session(0, domain(64, 48, 8), domain(64, 48, 10));
    let (mut pictures, effects) = shown(&depths);
    assert_eq!(
        pictures.modes(),
        [Mode::Single, Mode::SideBySide, Mode::Wipe]
    );
    show(&mut pictures, &effects);
    assert!(view(&pictures).notes[0].contains("cannot be compared"));
    // Each side shows its own value. No difference is asked for.
    let (generation, _, point, difference) =
        sample_asked(&pictures.input(Input::Sample(Some(3), Some(4))));
    assert!(!difference);
    // A difference that nobody asked for is not shown.
    pictures.sample_answer(generation, point, Some(255), Some(1023), Some(-768));
    let refused = view(&pictures);
    assert!(refused.sample_problem && refused.sample_copy.is_empty());
    let (generation, ..) = sample_asked(&pictures.input(Input::Sample(Some(3), Some(4))));
    pictures.sample_answer(generation, point, Some(255), Some(1023), None);
    assert_eq!(
        view(&pictures).sample_lines,
        [
            "Y luma (3, 4)",
            "A = 255 (8 bits), output 0",
            "B = 1023 (10 bits), output 0",
            "No difference: the sample values cannot be compared.",
        ]
    );
    // A value above the depth of its side is refused.
    let (generation, _, moved, _) = sample_asked(&pictures.input(Input::MoveSample(2, 0)));
    assert_eq!(moved.x, 5);
    pictures.sample_answer(generation, moved, Some(256), Some(0), None);
    assert!(view(&pictures).sample_problem);

    // Two sizes: each picture is fitted, and nothing claims one position.
    let sizes = session(0, domain(64, 48, 10), domain(128, 96, 10));
    let (mut pictures, effects) = shown(&sizes);
    assert_eq!(pictures.modes(), [Mode::Single, Mode::SideBySide]);
    let request = asked(&effects);
    assert_eq!(request.view, PictureView::Fit);
    for input in [
        Input::Zoom(3),
        Input::Sample(Some(1), Some(1)),
        Input::MoveSample(1, 0),
        Input::Mode(3),
    ] {
        assert_eq!(pictures.input(input), [], "{input:?}");
    }
    let fitted = view(&pictures);
    assert!(!fitted.shared && fitted.sample_lines.is_empty());
    assert!(fitted.notes[0].contains("scales each picture to fit"));
    // The two pictures of an answer may then have two sizes.
    let header = PairHeader {
        generation: request.generation,
        row: None,
        a: Some(side(&request, 0, (64, 48))),
        b: Some(side(&request, 0, (128, 96))),
        difference: None,
        refused: [None, None],
    };
    pictures.pictures(built(header));
    assert_eq!(view(&pictures).stage, Stage::Picture);
    assert_eq!(
        pictures.input(Input::Pick {
            x: 1,
            y: 1,
            width: 64,
            height: 48
        }),
        []
    );
}

#[test]
fn a_failed_engine_start_releases_the_sample_update_gate() {
    let (mut pictures, effects) = shown(&alike(0));
    show(&mut pictures, &effects);
    sample_asked(&pictures.input(Input::Pick {
        x: 32,
        y: 24,
        width: 64,
        height: 48,
    }));
    assert!(pictures.update_busy());
    pictures.spawn_failed("test");
    assert!(!pictures.update_busy());
}

#[test]
fn sample_values_are_exact_checked_and_follow_the_row() {
    let session = alike(0);
    let (mut pictures, effects) = shown(&session);
    show(&mut pictures, &effects);
    // A click in the middle of a 64 x 48 picture painted at 640 x 480.
    let (generation, ordinals, point, difference) = sample_asked(&pictures.input(Input::Pick {
        x: 325,
        y: 245,
        width: 640,
        height: 480,
    }));
    assert_eq!((point.plane, point.x, point.y), (SamplePlane::Y, 32, 24));
    assert_eq!((ordinals, difference), ([Some(0), Some(0)], true));
    assert!(pictures.update_busy());
    let waiting = view(&pictures);
    assert_eq!(waiting.sample_lines[1], "Studio reads the values.");
    let marker = waiting.marker.unwrap_or_default();
    assert!((marker.0 - 32.5 / 64.0).abs() < 1e-6 && (marker.1 - 24.5 / 48.0).abs() < 1e-6);

    // An answer for another coordinate, and one whose difference is not A − B.
    let other = SamplePoint { x: 31, ..point };
    pictures.sample_answer(generation, other, Some(1), Some(2), Some(-1));
    assert_eq!(view(&pictures).sample_lines[1], "Studio reads the values.");
    pictures.sample_answer(generation, point, Some(512), Some(520), Some(8));
    assert!(view(&pictures).sample_problem);

    // The keyboard moves the sample by one. The values are read again.
    let (generation, _, point, _) = sample_asked(&pictures.input(Input::MoveSample(1, -1)));
    assert_eq!((point.x, point.y), (33, 23));
    pictures.sample_answer(generation, point, Some(512), Some(520), Some(-8));
    assert!(!pictures.update_busy());
    let read = view(&pictures);
    assert_eq!(
        read.sample_lines,
        [
            "Y luma (33, 23)",
            "A = 512 (10 bits), output 0",
            "B = 520 (10 bits), output 0",
            "A − B = -8",
        ]
    );
    assert_eq!(read.sample_copy, read.sample_lines.join("\n"));
    assert_eq!(
        (read.sample_x.as_str(), read.sample_y.as_str()),
        ("33", "23")
    );
    // The same answer again changes nothing.
    pictures.sample_answer(generation, point, Some(1), Some(1), Some(0));
    assert_eq!(view(&pictures).sample_lines[3], "A − B = -8");

    // A step keeps the coordinate. The pictures come first, then the values.
    let effects = pictures.input(Input::Step(1));
    assert_eq!(view(&pictures).sample_lines[1], "Studio reads the values.");
    let (_, ordinals, point, _) = sample_asked(&show(&mut pictures, &effects));
    assert_eq!(ordinals, [Some(1), Some(1)]);
    assert_eq!((point.x, point.y), (33, 23));
    // A coordinate outside the plane is not sent.
    let effects = pictures.input(Input::Sample(Some(64), Some(0)));
    assert!(sends_nothing(&effects), "{effects:?}");
    let refused = view(&pictures);
    assert!(refused.sample_problem);
    assert_eq!(
        refused.sample_lines,
        ["Enter X from 0 to 63 and Y from 0 to 47."]
    );
    // Another plane has other coordinates: the sample goes.
    let effects = pictures.input(Input::Surface(2));
    assert_eq!(view(&pictures).sample_lines, [""; 0]);
    // The U plane of a 64 x 48 picture in 4:2:0 has 32 x 24 samples.
    pictures.pictures(answer(&asked(&effects), (32, 24)));
    assert_eq!(view(&pictures).stage, Stage::Picture);
    let (_, _, point, _) = sample_asked(&pictures.input(Input::Sample(Some(31), Some(23))));
    assert_eq!(point.plane, SamplePlane::U);
    assert!(sends_nothing(
        &pictures.input(Input::Sample(Some(32), Some(23)))
    ));
    assert!(view(&pictures).sample_problem);
    pictures.input(Input::ClearSample);
    assert_eq!(view(&pictures).sample_lines, [""; 0]);
}

#[test]
fn a_row_without_pictures_reads_no_sample() {
    let session = alike(0);
    let (mut pictures, effects) = shown(&session);
    show(&mut pictures, &effects);
    sample_asked(&pictures.input(Input::Sample(Some(3), Some(2))));
    let generation = asked(&pictures.input(Input::Step(1))).generation;
    assert_eq!(view(&pictures).sample_lines[1], "Studio reads the values.");
    // The pictures of the row fail: the values are never asked for.
    let effects = pictures.unavailable(
        generation,
        PictureFailure::Unreadable,
        "Bad frame.",
        (None, None),
    );
    assert!(sends_nothing(&effects), "{effects:?}");
    let lines = view(&pictures).sample_lines;
    assert_eq!(lines[1], "No values: the row has no picture in this view.");
}

#[test]
fn a_changed_file_removes_every_picture() {
    let session = alike(0);
    let (mut pictures, effects) = shown(&session);
    show(&mut pictures, &effects);
    let effects = pictures.input(Input::Step(1));
    let generation = asked(&effects).generation;
    // The failure of a replaced request changes nothing.
    assert_eq!(
        pictures.unavailable(
            generation - 1,
            PictureFailure::SourceChanged,
            "old",
            (None, None)
        ),
        []
    );
    assert_eq!(view(&pictures).stage, Stage::Picture);
    let identity = session.identity().unwrap_or_else(|| unreachable!());
    let b = identity.b.input.path().clone();
    let effects = pictures.unavailable(
        generation,
        PictureFailure::SourceChanged,
        "Side B: The document changed.",
        (Some(b.clone()), Some(Side::B)),
    );
    assert!(sends_nothing(&effects), "{effects:?}");
    let changed = view(&pictures);
    assert_eq!(changed.stage, Stage::Unavailable);
    assert!(
        changed.message.starts_with("A file changed"),
        "{}",
        changed.message
    );
    assert_eq!(pictures.picture_bytes(), 0);
    assert!(changed.panes.iter().all(|pane| pane.pixels.is_none()));
    // No row of this session is asked for again.
    for input in [Input::Step(-1), Input::Seek(3), Input::Zoom(1)] {
        assert!(sends_nothing(&pictures.input(input)), "{input:?}");
    }
    assert_eq!(view(&pictures).stage, Stage::Unavailable);
    // The area reports the change once, for the record of changed files:
    // the engine named the file of side B.
    let side_b = Found {
        asked: b.clone(),
        file: Some(b.clone()),
        expected: Some(b.clone()),
    };
    assert_eq!(pictures.take_change_report(), Some(vec![side_b]));
    assert_eq!(pictures.take_change_report(), None);
    let mut files = ChangedFiles::default();
    files.observe(&b, Some(&b), None, 0);
    assert!(sends_nothing(&pictures.sync(Some(&session), true, &files)));
    assert_eq!(view(&pictures).stage, Stage::Unavailable);
    // A read that started after the report makes the pictures valid again.
    let read = files.start();
    files.verify_identity(&identity, &session.files(), read);
    let effects = pictures.sync(Some(&session), true, &files);
    assert!(asked(&effects).generation > generation);

    // Another failure belongs to its row only.
    let (mut pictures, effects) = shown(&session);
    let generation = asked(&effects).generation;
    pictures.unavailable(
        generation,
        PictureFailure::OutOfRange,
        "Side B: there is no frame 0",
        (None, None),
    );
    let failed = view(&pictures);
    assert_eq!(failed.stage, Stage::Unavailable);
    assert!(failed.message.contains("there is no frame 0"));
    let effects = pictures.input(Input::Step(1));
    assert_eq!(asked(&effects).b, Some(1));
}

/// A report in the record of changed files removes the settled picture of
/// the pair at the next sync.
#[test]
fn a_report_in_the_record_removes_the_settled_picture() {
    let session = alike(0);
    let (mut pictures, effects) = shown(&session);
    show(&mut pictures, &effects);
    assert_eq!(view(&pictures).stage, Stage::Picture);
    assert!(pictures.picture_bytes() > 0);
    let identity = session.identity().unwrap_or_else(|| unreachable!());
    let mut files = ChangedFiles::default();
    files.observe(
        identity.a.input.path(),
        Some(identity.a.input.path()),
        None,
        0,
    );
    assert!(sends_nothing(&pictures.sync(Some(&session), true, &files)));
    assert_eq!(view(&pictures).stage, Stage::Unavailable);
    assert_eq!(pictures.picture_bytes(), 0);
    assert!(pictures.changed());
    assert_eq!(
        pictures.take_change_report(),
        None,
        "the record has the report"
    );
}

#[test]
fn no_alignment_means_no_picture() {
    // Timestamps without a clock on either side map nothing.
    let mut refused = alike(0);
    refused.edit_setup(|setup| setup.basis = AlignmentBasis::Timestamps);
    let (mut pictures, effects) = shown(&refused);
    assert_eq!(effects, []);
    assert_eq!((pictures.rows(), pictures.position()), (0, None));
    let none = view(&pictures);
    assert!(none.available);
    assert!(none.can_assume, "alignment by order is offered in place");
    assert_eq!(none.stage, Stage::Unavailable);
    assert!(
        none.message.contains("no picture without an alignment"),
        "{}",
        none.message
    );
    assert_eq!(pictures.input(Input::Step(1)), []);
    assert_eq!(pictures.input(Input::Seek(0)), []);
}

#[test]
fn a_policy_change_starts_a_new_epoch_and_keeps_the_outputs() {
    let session = alike(0);
    let (mut pictures, effects) = shown(&session);
    show(&mut pictures, &effects);
    let effects = pictures.input(Input::Seek(3));
    let old = asked(&effects);
    assert_eq!((old.a, old.b), (Some(3), Some(3)));
    // The same pair again changes nothing.
    assert_eq!(
        pictures.sync(Some(&session), true, &ChangedFiles::default()),
        []
    );

    // A new offset: output 3 of side B is now matched with output 1 of side A.
    let moved = alike(2);
    let effects = pictures.sync(Some(&moved), true, &ChangedFiles::default());
    let new = asked(&effects);
    assert_eq!((new.a, new.b), (Some(1), Some(3)));
    let pair = Position {
        a: Some(1),
        b: Some(3),
    };
    assert_eq!(pictures.position(), Some(pair));
    // The pictures of the old policy are gone, and its answer is not used.
    assert_eq!(view(&pictures).stage, Stage::Loading);
    assert_eq!(pictures.pictures(answer(&old, FRAME)), []);
    assert_eq!(view(&pictures).stage, Stage::Loading);
    show(&mut pictures, &effects);
    assert_eq!(view(&pictures).panes[0].label, "Side B · output 3");

    // The film grain policy is part of each request.
    let mut grainless = alike(2);
    grainless.setup.grain = GrainPolicy::Skip;
    let effects = pictures.sync(Some(&grainless), true, &ChangedFiles::default());
    assert_eq!(asked(&effects).grain, GrainPolicy::Skip);
    assert_eq!(view(&pictures).stage, Stage::Loading);
}

#[test]
fn a_saved_position_is_selected_again_only_for_the_same_facts() {
    // Offset 2: rows 0 and 1 have side B only, row 6 does not exist.
    let session = alike(2);
    let unmatched = Position {
        a: None,
        b: Some(1),
    };
    let saved = |position, identity| SavedComparison {
        setup: session.setup.clone(),
        identity,
        position: Some(position),
        view: SavedView::default(),
    };
    let mut pictures = Pictures::default();
    pictures.restore(Some(&saved(unmatched, session.identity())));
    // Before the read the restored position is what a save keeps.
    assert_eq!(pictures.saved_position(), Some(unmatched));
    assert_eq!(pictures.input(AREA), []);
    assert_eq!(pictures.sync(None, true, &ChangedFiles::default()), []);
    let effects = pictures.sync(Some(&session), true, &ChangedFiles::default());
    let request = asked(&effects);
    assert_eq!((request.a, request.b), (None, Some(1)));
    assert_eq!(pictures.position(), Some(unmatched));
    assert_eq!(pictures.saved_position(), Some(unmatched));

    // Other facts: the saved row is not used.
    let mut other = Pictures::default();
    let mut changed = session.identity();
    if let Some(identity) = &mut changed {
        identity.codec_revision = "other".into();
    }
    other.restore(Some(&saved(unmatched, changed)));
    assert_eq!(other.input(AREA), []);
    let request = asked(&other.sync(Some(&session), true, &ChangedFiles::default()));
    assert_eq!((request.a, request.b), (None, Some(0)));
    // A position without an identity is never used.
    let mut unread = Pictures::default();
    unread.restore(Some(&saved(unmatched, None)));
    assert_eq!(unread.saved_position(), None);
}

#[test]
fn the_area_keeps_no_picture_and_no_process_when_hidden_or_closed() {
    let session = alike(0);
    let (mut pictures, effects) = shown(&session);
    let first = asked(&effects);
    show(&mut pictures, &effects);
    assert!(pictures.picture_bytes() > 0);
    pictures.input(Input::Step(1));

    // Another workspace is shown.
    assert_eq!(
        pictures.sync(Some(&session), false, &ChangedFiles::default()),
        [Effect::Release]
    );
    assert_eq!(pictures.picture_bytes(), 0);
    assert_eq!(
        pictures.sync(Some(&session), false, &ChangedFiles::default()),
        []
    );
    assert_eq!(pictures.input(Input::Step(1)), []);
    // The end of the process that was let go is not a failure.
    assert_eq!(pictures.process_ended("exit 0", false), []);
    // Compare is shown again: the selected row is asked for again.
    let effects = pictures.sync(Some(&session), true, &ChangedFiles::default());
    let again = asked(&effects);
    assert!(again.generation > first.generation);
    assert_eq!((again.a, again.b), (Some(2), Some(2)));
    show(&mut pictures, &effects);

    // The comparison closes.
    assert_eq!(
        pictures.sync(None, true, &ChangedFiles::default()),
        [Effect::Release]
    );
    assert_eq!(pictures.picture_bytes(), 0);
    assert!(!view(&pictures).available);
    assert_eq!(pictures.position(), None);
    assert_eq!(pictures.pictures(answer(&again, FRAME)), []);
    assert_eq!(pictures.picture_bytes(), 0);
}

#[test]
fn a_process_that_dies_is_started_again_a_few_times_only() {
    let session = alike(0);
    let (mut pictures, mut effects) = shown(&session);
    for _ in 0..MAX_DEATHS {
        let before = asked(&effects).generation;
        effects = pictures.process_ended("signal 9", false);
        assert!(asked(&effects).generation > before);
        assert_eq!(view(&pictures).stage, Stage::Loading);
    }
    assert_eq!(pictures.process_ended("signal 9", false), []);
    let broken = view(&pictures);
    assert_eq!(broken.stage, Stage::Unavailable);
    assert!(broken.message.contains("The engine stopped. signal 9"));
    assert_eq!(pictures.input(Input::Step(1)), []);

    // An answer resets the count. An incompatible engine stops at once.
    let (mut pictures, _) = shown(&session);
    let effects = pictures.process_ended("signal 9", false);
    assert_eq!(pictures.deaths, 1);
    show(&mut pictures, &effects);
    assert_eq!(pictures.deaths, 0);
    pictures.input(Input::Step(1));
    assert_eq!(pictures.process_ended("version 28", true), []);
    assert_eq!(view(&pictures).stage, Stage::Unavailable);
    // A start failure lets no process run.
    let (mut pictures, _) = shown(&session);
    assert_eq!(pictures.spawn_failed("no engine"), []);
    assert!(view(&pictures).message.contains("cannot start the engine"));
    assert_eq!(pictures.input(Input::Step(1)), []);
}

/// The comparison of `session` with the picture view `view`.
fn saved_with(session: &ComparisonSession, view: SavedView) -> SavedComparison {
    SavedComparison {
        setup: session.setup.clone(),
        identity: session.identity(),
        position: None,
        view,
    }
}

#[test]
fn a_saved_picture_view_is_shown_again_with_its_comparison() {
    let session = alike(0);
    let (mut pictures, effects) = shown(&session);
    show(&mut pictures, &effects);
    for input in [
        mode(Mode::Difference, &pictures),
        Input::Signed(false),
        Input::Gain(GAINS.len() - 1),
        Input::Surface(0),
        Input::Zoom(5),
        Input::Pan(-10_000, -10_000),
        Input::Pan(32, 16),
        Input::Wipe(250),
        Input::Show(Side::A),
    ] {
        pictures.input(input);
    }
    let saved = pictures.saved_view();
    assert_eq!(
        saved,
        SavedView {
            mode: Mode::Difference,
            side: Side::A,
            surface: PictureSurface::Y,
            zoom: 16,
            origin: Some((2, 1)),
            wipe: 250,
            display: DifferenceDisplay {
                signed: false,
                gain: MAX_DIFFERENCE_GAIN,
            },
        }
    );

    let mut restored = Pictures::default();
    restored.restore(Some(&saved_with(&session, saved)));
    // Before the read the saved view is what a save keeps.
    assert_eq!(restored.saved_view(), saved);
    assert_eq!(restored.input(AREA), []);
    assert_eq!(restored.sync(None, true, &ChangedFiles::default()), []);
    let request = asked(&restored.sync(Some(&session), true, &ChangedFiles::default()));
    assert_eq!(restored.saved_view(), saved);
    assert_eq!(request.surface, PictureSurface::Y);
    assert_eq!(
        request.content,
        PairContent::Difference {
            display: saved.display
        }
    );
    assert_eq!(
        request.view,
        PictureView::Zoom {
            x: 2,
            y: 1,
            factor: 16
        }
    );
    let shown = view(&restored);
    assert!(shown.difference && (shown.wipe - 0.25).abs() < f32::EPSILON && !shown.showing_b);
    assert!(shown.notes.iter().all(|note| !note.contains("saved")));
    // A view is display only: the rows and the position are the same.
    assert_eq!(restored.rows(), pictures.rows());
    assert_eq!(restored.position(), pictures.position());
}

#[test]
fn a_saved_difference_falls_back_to_a_visual_view_when_values_cannot_be_compared() {
    let difference = SavedView {
        mode: Mode::Difference,
        surface: PictureSurface::Y,
        zoom: 2,
        ..SavedView::default()
    };
    // Two depths at one size: no difference, but one zoom.
    let depths = session(0, domain(64, 48, 8), domain(64, 48, 10));
    let mut pictures = Pictures::default();
    pictures.restore(Some(&saved_with(&depths, difference)));
    pictures.input(AREA);
    let request = asked(&pictures.sync(Some(&depths), true, &ChangedFiles::default()));
    assert_eq!(request.content, PairContent::Sides);
    assert_eq!(request.surface, PictureSurface::Y);
    assert!(matches!(request.view, PictureView::Zoom { factor: 2, .. }));
    let fallback = view(&pictures);
    assert!(fallback.single && !fallback.difference);
    assert!(
        fallback.notes[0].contains("showed Difference")
            && fallback.notes[0].contains("side A or B"),
        "{:?}",
        fallback.notes
    );
    // The note goes when the user picks a mode.
    pictures.input(mode(Mode::Wipe, &pictures));
    assert!(view(&pictures).notes.iter().all(|n| !n.contains("saved")));

    // Two sizes: no shared zoom either. Each picture is fitted.
    let sizes = session(0, domain(64, 48, 10), domain(128, 96, 10));
    let mut pictures = Pictures::default();
    pictures.restore(Some(&saved_with(&sizes, difference)));
    pictures.input(AREA);
    let request = asked(&pictures.sync(Some(&sizes), true, &ChangedFiles::default()));
    assert_eq!(request.view, PictureView::Fit);
    assert_eq!(pictures.saved_view().zoom, 0);
}

#[test]
fn a_journalled_view_outside_its_limits_gives_the_default_view() {
    let session = alike(0);
    let wrong = [
        SavedView {
            zoom: 3,
            ..SavedView::default()
        },
        SavedView {
            wipe: WIPE_STEPS + 1,
            ..SavedView::default()
        },
        SavedView {
            display: DifferenceDisplay {
                signed: true,
                gain: MAX_DIFFERENCE_GAIN + 1,
            },
            mode: Mode::Difference,
            ..SavedView::default()
        },
    ];
    for saved in wrong {
        assert!(!saved.is_valid());
        let mut pictures = Pictures::default();
        pictures.restore(Some(&saved_with(&session, saved)));
        pictures.input(AREA);
        let request = asked(&pictures.sync(Some(&session), true, &ChangedFiles::default()));
        assert_eq!(request.view, PictureView::Fit);
        assert_eq!(pictures.saved_view(), SavedView::default());
        assert!(view(&pictures).notes[0].contains("outside its limits"));
    }
    // A saved pan outside the picture is kept inside it.
    let far = SavedView {
        zoom: 4,
        origin: Some((u32::MAX, u32::MAX)),
        ..SavedView::default()
    };
    let mut pictures = Pictures::default();
    pictures.restore(Some(&saved_with(&session, far)));
    pictures.input(AREA);
    let request = asked(&pictures.sync(Some(&session), true, &ChangedFiles::default()));
    let PictureView::Zoom { x, y, factor: 4 } = request.view else {
        unreachable!("{:?}", request.view)
    };
    assert!(x < FRAME.0 && y < FRAME.1);
}

#[test]
fn a_reference_picture_reports_its_imported_grain_variant() {
    use studio_domain::compare::{ExternalReference, ReferenceFormat};

    let mut setup = ComparisonSetup::new(
        Reference::External(ExternalReference {
            path: WirePath::Utf8("/media/reference.y4m".into()),
            grain: GrainPolicy::Skip,
            format: ReferenceFormat::Y4m,
        }),
        stream("b.ivf"),
    );
    setup.basis = AlignmentBasis::AssumedOffset { offset: 0 };
    assert_eq!(setup.grain, GrainPolicy::Apply);
    let session = read(
        setup,
        "rev".into(),
        facts(700, 4, domain(64, 48, 8)),
        facts(900, 4, domain(64, 48, 8)),
    );
    let (mut pictures, effects) = shown(&session);
    let Some(Effect::Send(
        _,
        Command::ComparePictures {
            generation,
            a,
            b,
            grain,
            surface,
            ..
        },
    )) = effects.last()
    else {
        unreachable!("no picture request in {effects:?}")
    };
    assert!(matches!(
        a.as_ref().map(|output| &output.target),
        Some(PictureTarget::Reference { .. })
    ));
    let request = Asked {
        generation: *generation,
        a: a.as_ref().map(|output| output.ordinal),
        b: b.as_ref().map(|output| output.ordinal),
        surface: *surface,
        content: PairContent::Sides,
        view: PictureView::Fit,
        size: PictureBox::clamped(716, 403),
        grain: *grain,
    };
    let mut header = PairHeader {
        generation: *generation,
        row: None,
        a: request.a.map(|ordinal| side(&request, ordinal, FRAME)),
        b: request.b.map(|ordinal| side(&request, ordinal, FRAME)),
        difference: None,
        refused: [None, None],
    };
    // The engine reads the imported variant of the reference and says so.
    let reference = header
        .a
        .as_mut()
        .unwrap_or_else(|| unreachable!("no side A"));
    reference.origin = PictureOrigin::Source;
    reference.options.grain = GrainPolicy::Skip;
    assert_eq!(pictures.pictures(built(header)), []);
    assert_eq!(view(&pictures).stage, Stage::Picture);
}

/// The answer to `asked` when the engine refuses side A and renders side B.
fn without_side_a(asked: &Asked) -> PairPictures {
    built(PairHeader {
        generation: asked.generation,
        row: None,
        a: None,
        b: asked.b.map(|ordinal| side(asked, ordinal, FRAME)),
        difference: None,
        refused: [
            Some(SideRefusal {
                code: PictureFailure::Unsupported,
                message: "Side A: RGB preview requires a declared color range.".into(),
            }),
            None,
        ],
    })
}

/// Side A has no RGB picture. Each mode shows what it can, and the reason
/// for side A as text. A flip shows the other side at once.
#[test]
fn a_refused_side_keeps_the_other_side_in_every_mode() {
    const REASON: &str = "Side A: RGB preview requires a declared color range.";
    let session = alike(0);
    let (mut pictures, effects) = shown(&session);
    let request = asked(&effects);
    assert_eq!((request.a, request.b), (Some(0), Some(0)));
    pictures.pictures(without_side_a(&request));

    // Single B shows side B.
    let single = view(&pictures);
    assert_eq!(single.stage, Stage::Picture);
    assert!(single.showing_b && single.panes[0].pixels.is_some());
    assert_eq!(single.panes[0].label, "Side B · output 0");
    // Single A shows the reason, with no new request. So does holding O.
    for (input, release) in [
        (Input::Show(Side::A), None),
        (Input::Show(Side::B), Some(Input::Hold(true))),
    ] {
        assert!(sends_nothing(&pictures.input(input)));
        if let Some(hold) = release {
            assert!(sends_nothing(&pictures.input(hold)));
        }
        let flipped = view(&pictures);
        assert_eq!(flipped.stage, Stage::Picture);
        assert!(!flipped.showing_b && flipped.panes[0].pixels.is_none());
        assert_eq!(flipped.panes[0].label, REASON);
        assert!(flipped.spoken.contains(REASON), "{}", flipped.spoken);
        assert!(!flipped.spoken.contains(".."), "{}", flipped.spoken);
    }
    assert!(sends_nothing(&pictures.input(Input::Hold(false))));
    assert!(view(&pictures).panes[0].pixels.is_some());

    // Side by side shows side B next to the reason for side A.
    let effects = pictures.input(mode(Mode::SideBySide, &pictures));
    pictures.pictures(without_side_a(&asked(&effects)));
    let two = view(&pictures);
    assert_eq!(
        (two.stage, two.arrangement),
        (Stage::Picture, Arrangement::Two)
    );
    assert!(two.panes[0].pixels.is_none() && two.panes[1].pixels.is_some());
    assert_eq!(two.panes[0].label, REASON);

    // A wipe needs both pictures. With one, it shows that picture with
    // its own label, and the reason for the other side.
    let effects = pictures.input(mode(Mode::Wipe, &pictures));
    pictures.pictures(without_side_a(&asked(&effects)));
    let wipe = view(&pictures);
    assert_eq!(
        (wipe.stage, wipe.arrangement),
        (Stage::Picture, Arrangement::One)
    );
    assert!(wipe.panes[0].pixels.is_some() && wipe.panes[1].pixels.is_none());
    assert_eq!(wipe.panes[0].label, format!("Side B · output 0. {REASON}"));
    assert!(wipe.spoken.contains(REASON), "{}", wipe.spoken);
    assert!(!wipe.spoken.contains(".."), "{}", wipe.spoken);

    // A difference needs both sides. An answer with a refusal is not one,
    // and the engine refuses the whole row.
    let effects = pictures.input(mode(Mode::Difference, &pictures));
    let request = asked(&effects);
    pictures.pictures(PairPictures {
        refused: without_side_a(&request).refused,
        ..answer(&request, FRAME)
    });
    let wrong = view(&pictures);
    assert_eq!(wrong.stage, Stage::Unavailable);
    assert!(wrong.panes.iter().all(|pane| pane.pixels.is_none()));
    let effects = pictures.input(Input::Step(1));
    let request = asked(&effects);
    pictures.unavailable(
        request.generation,
        PictureFailure::Unsupported,
        REASON,
        (None, None),
    );
    let difference = view(&pictures);
    assert_eq!(difference.stage, Stage::Unavailable);
    assert!(
        difference.message.contains(REASON),
        "{}",
        difference.message
    );
}

fn side_a_refusal(code: PictureFailure) -> SideRefusal {
    SideRefusal {
        code,
        message: "Side A: refused.".into(),
    }
}

/// The app does not rely on the wire checks alone: a side with a picture
/// and a refusal is a wrong answer.
#[test]
fn a_side_with_a_picture_and_a_refusal_is_a_wrong_answer() {
    let (mut pictures, effects) = shown(&alike(0));
    let request = asked(&effects);
    pictures.pictures(PairPictures {
        refused: [Some(side_a_refusal(PictureFailure::Unsupported)), None],
        ..answer(&request, FRAME)
    });
    assert_eq!(view(&pictures).stage, Stage::Unavailable);
    assert!(pictures.shown.is_none());
}

/// A changed file ends the whole request. As the refusal of one side it is
/// a wrong answer, so the picture of side B does not stay on screen.
#[test]
fn a_changed_file_as_a_side_refusal_is_a_wrong_answer() {
    let (mut pictures, effects) = shown(&alike(0));
    let request = asked(&effects);
    pictures.pictures(PairPictures {
        a: None,
        refused: [Some(side_a_refusal(PictureFailure::SourceChanged)), None],
        ..answer(&request, FRAME)
    });
    assert_eq!(view(&pictures).stage, Stage::Unavailable);
    assert!(pictures.shown.is_none());
    // The same answer with a refusal of side A only is shown.
    let request = asked(&pictures.input(Input::Step(1)));
    pictures.pictures(without_side_a(&request));
    assert_eq!(view(&pictures).stage, Stage::Picture);
}

#[test]
fn the_sample_marker_waits_for_the_picture_of_its_row() {
    let session = alike(0);
    let (mut pictures, effects) = shown(&session);
    show(&mut pictures, &effects);
    assert!(pictures.rows() > 1);
    let row = Position {
        a: Some(1),
        b: Some(1),
    };
    let point = SamplePoint {
        plane: SamplePlane::Y,
        x: 32,
        y: 24,
    };
    let effects = pictures.select_mismatch_sample(row, point, true);
    assert_eq!(pictures.position(), Some(row));
    // Row 0 is still on screen. The marker of row 1 is not drawn on it.
    assert_eq!(view(&pictures).marker, None);
    show(&mut pictures, &effects);
    assert!(view(&pictures).marker.is_some());
}

/// The answer to `asked` when the engine cannot read side A.
fn unreadable_side_a(asked: &Asked) -> PairPictures {
    let mut pictures = without_side_a(asked);
    pictures.refused[0] = Some(SideRefusal {
        code: PictureFailure::Unreadable,
        message: "Side A: the read failed.".into(),
    });
    pictures
}

#[test]
fn panning_back_to_an_unreadable_pair_redraws_retry() {
    let (mut pictures, effects) = shown(&alike(0));
    pictures.pictures(answer(&asked(&effects), FRAME));
    pictures.input(Input::Resized {
        width: 32,
        height: 24,
        gap: 0,
    });
    let zoom = asked(&pictures.input(Input::Zoom(1)));
    pictures.pictures(unreadable_side_a(&zoom));
    assert!(view(&pictures).can_retry);
    pictures.input(Input::Pan(1, 0));
    assert!(!view(&pictures).can_retry);
    assert!(pictures.take_dirty());
    let cancel = pictures.input(Input::Pan(-1, 0));
    assert!(matches!(
        cancel.as_slice(),
        [Effect::Send(_, Command::StopPlayback)]
    ));
    assert!(pictures.take_dirty());
    assert!(view(&pictures).can_retry);
}

/// Item 4 of #383: a row with one side that the engine could not read is
/// settled. Only the user asks for it again.
#[test]
fn the_user_can_read_a_partial_row_again_after_an_unreadable_side() {
    let (mut pictures, effects) = shown(&alike(0));
    let first = asked(&effects);
    // A side that the engine does not support reads the same way again.
    pictures.pictures(without_side_a(&first));
    assert!(!view(&pictures).can_retry);
    assert!(sends_nothing(&pictures.input(Input::Retry)));

    let request = asked(&pictures.input(Input::Step(1)));
    pictures.pictures(unreadable_side_a(&request));
    let partial = view(&pictures);
    assert_eq!(partial.stage, Stage::Picture);
    assert!(partial.can_retry);
    // No other input asks for the settled row again.
    assert!(sends_nothing(&pictures.input(Input::Show(Side::A))));

    let again = asked(&pictures.input(Input::Retry));
    assert!(again.generation > request.generation);
    assert_eq!((again.a, again.b), (Some(1), Some(1)));
    assert_eq!(view(&pictures).stage, Stage::Loading);
    pictures.pictures(answer(&again, FRAME));
    let full = view(&pictures);
    assert_eq!(full.stage, Stage::Picture);
    assert!(!full.can_retry);
    assert!(sends_nothing(&pictures.input(Input::Retry)));
}

/// Item 5 of #383: the one picture of a row with one side has the frame
/// size that both sides share.
#[test]
fn the_picture_of_a_row_with_one_side_has_the_shared_frame_size() {
    let (mut pictures, effects) = shown(&alike(0));
    show(&mut pictures, &effects);
    let request = asked(&pictures.input(Input::Seek(4)));
    assert_eq!((request.a, request.b), (None, Some(4)));
    pictures.pictures(answer(&request, (32, 24)));
    let wrong = view(&pictures);
    assert_eq!(wrong.stage, Stage::Unavailable);
    assert!(wrong.message.contains("one geometry"), "{}", wrong.message);
    assert_eq!(pictures.picture_bytes(), 0);

    // A row with a refused side follows the same rule.
    let request = asked(&pictures.input(Input::Seek(1)));
    let mut partial = without_side_a(&request);
    if let Some(b) = &mut partial.b {
        b.header.frame_width = 32;
        b.header.frame_height = 24;
    }
    pictures.pictures(partial);
    assert_eq!(view(&pictures).stage, Stage::Unavailable);

    let request = asked(&pictures.input(Input::Seek(4)));
    pictures.pictures(answer(&request, FRAME));
    assert_eq!(view(&pictures).stage, Stage::Picture);
}

/// Item 7 of #383: when the engine cannot read the values of all sides of
/// a partial row, Studio reads the values of the side with a picture.
#[test]
fn a_partial_row_reads_the_sample_of_the_side_with_a_picture() {
    let (mut pictures, effects) = shown(&alike(0));
    pictures.pictures(unreadable_side_a(&asked(&effects)));
    let (generation, sides, point, difference) =
        sample_asked(&pictures.input(Input::Sample(Some(3), Some(2))));
    assert_eq!((sides, difference), ([Some(0), Some(0)], true));

    let effects = pictures.unavailable(
        generation,
        PictureFailure::Unreadable,
        "Side A: the read failed.",
        (None, None),
    );
    let (visible, sides, again, difference) = sample_asked(&effects);
    assert_eq!((sides, again, difference), ([None, Some(0)], point, false));
    assert!(!view(&pictures).sample_problem);
    // An answer with a value of the side that the request did not name is wrong.
    pictures.sample_answer(visible, point, Some(1), Some(77), None);
    assert!(view(&pictures).sample_problem);

    let (visible, ..) = sample_asked(&pictures.input(Input::Sample(Some(3), Some(2))));
    let effects = pictures.unavailable(
        visible,
        PictureFailure::Unreadable,
        "Side A: again.",
        (None, None),
    );
    let (visible, sides, ..) = sample_asked(&effects);
    assert_eq!(sides, [None, Some(0)]);
    pictures.sample_answer(visible, point, None, Some(77), None);
    let read = view(&pictures);
    assert!(!read.sample_problem);
    assert_eq!(
        read.sample_lines,
        [
            "Y luma (3, 2)",
            "A: no value. Studio cannot read output 0.",
            "B = 77 (10 bits), output 0",
            "No difference: one side has no value.",
        ]
    );

    // The side with a picture can fail too. Studio does not ask again.
    let (generation, ..) = sample_asked(&pictures.input(Input::MoveSample(1, 0)));
    let (visible, ..) = sample_asked(&pictures.unavailable(
        generation,
        PictureFailure::Unreadable,
        "Side A: the read failed.",
        (None, None),
    ));
    let effects = pictures.unavailable(
        visible,
        PictureFailure::Unreadable,
        "Side B: bad.",
        (None, None),
    );
    assert!(sends_nothing(&effects), "{effects:?}");
    let failed = view(&pictures);
    assert!(failed.sample_problem);
    assert_eq!(
        failed.sample_lines,
        ["Studio cannot read the sample. Side B: bad."]
    );
}

/// Item 16 of #383: a changed file in a request for one side is a report
/// about the file of that side only.
#[test]
fn a_changed_file_report_names_the_sides_of_the_failed_request() {
    let session = alike(0);
    let identity = session.identity().unwrap_or_else(|| unreachable!());
    let (a, b) = (
        identity.a.input.path().clone(),
        identity.b.input.path().clone(),
    );

    // A row with side B only.
    let (mut pictures, effects) = shown(&session);
    show(&mut pictures, &effects);
    let request = asked(&pictures.input(Input::Seek(4)));
    assert_eq!((request.a, request.b), (None, Some(4)));
    pictures.unavailable(
        request.generation,
        PictureFailure::SourceChanged,
        "Changed.",
        (Some(b.clone()), Some(Side::B)),
    );
    let found = |asked: &WirePath, file: Option<&WirePath>| Found {
        asked: asked.clone(),
        file: file.cloned(),
        expected: Some(asked.clone()),
    };
    assert_eq!(
        pictures.take_change_report(),
        Some(vec![found(&b, Some(&b))])
    );
    assert!(pictures.changed());

    // A sample request of a matched row names both sides.
    let (mut pictures, effects) = shown(&session);
    show(&mut pictures, &effects);
    let (generation, ..) = sample_asked(&pictures.input(Input::Sample(Some(3), Some(2))));
    // The engine did not say which side changed: no report names a file.
    pictures.unavailable(
        generation,
        PictureFailure::SourceChanged,
        "Changed.",
        (None, None),
    );
    assert_eq!(
        pictures.take_change_report(),
        Some(vec![found(&a, None), found(&b, None)])
    );

    // A sample request for the side with a picture names that side.
    let (mut pictures, effects) = shown(&session);
    pictures.pictures(unreadable_side_a(&asked(&effects)));
    let (generation, ..) = sample_asked(&pictures.input(Input::Sample(Some(3), Some(2))));
    let (visible, ..) = sample_asked(&pictures.unavailable(
        generation,
        PictureFailure::Unreadable,
        "Side A: the read failed.",
        (None, None),
    ));
    // The only named side gets the file of the answer.
    let answer = (Some(b.clone()), None);
    pictures.unavailable(visible, PictureFailure::SourceChanged, "Changed.", answer);
    assert_eq!(
        pictures.take_change_report(),
        Some(vec![found(&b, Some(&b))])
    );
}

/// Review of #383: a wipe of a row with side B only, when the engine
/// refused side B, names side B and its reason. Side A is not in the row.
#[test]
fn a_wipe_of_a_row_with_a_refused_side_b_only_names_side_b() {
    const REASON: &str = "Side B: the read failed.";
    // The header of the wire has a picture. `PairPictures` itself allows
    // none, and the view must not name a side that the row does not hold.
    let refused_b = |asked: &Asked| PairPictures {
        generation: asked.generation,
        row: None,
        a: None,
        b: None,
        difference: None,
        refused: [
            None,
            Some(SideRefusal {
                code: PictureFailure::Unreadable,
                message: REASON.into(),
            }),
        ],
    };
    let (mut pictures, effects) = shown(&alike(0));
    show(&mut pictures, &effects);
    let request = asked(&pictures.input(Input::Seek(4)));
    assert_eq!((request.a, request.b), (None, Some(4)));
    pictures.pictures(refused_b(&request));
    let effects = pictures.input(mode(Mode::Wipe, &pictures));
    if !effects.is_empty() {
        pictures.pictures(refused_b(&asked(&effects)));
    }
    let wipe = view(&pictures);
    assert_eq!(wipe.arrangement, Arrangement::One);
    assert!(wipe.panes.iter().all(|pane| pane.pixels.is_none()));
    assert_eq!(wipe.panes[0].label, REASON);
    assert!(wipe.spoken.contains(REASON), "{}", wipe.spoken);
    assert!(!wipe.spoken.contains(".."), "{}", wipe.spoken);
    assert!(
        !wipe.spoken.contains("Side A has no picture"),
        "{}",
        wipe.spoken
    );
}

fn asked_play(effects: &[Effect]) -> (u64, Box<ComparePlayRequest>) {
    effects
        .iter()
        .rev()
        .find_map(|effect| match effect {
            Effect::Send(id, Command::ComparePlay { request }) => {
                assert_eq!(*id, request.generation);
                Some((*id, request.clone()))
            }
            _ => None,
        })
        .unwrap_or_else(|| unreachable!("no ComparePlay request in {effects:?}"))
}

fn play_answer(
    request: &ComparePlayRequest,
    row: u64,
    a: Option<u64>,
    b: Option<u64>,
) -> PairPictures {
    let asked = Asked {
        generation: request.generation,
        a,
        b,
        surface: request.surface,
        content: request.content,
        view: request.view,
        size: request.size,
        grain: request.grain,
    };
    let mut header = PairHeader {
        generation: request.generation,
        row: Some(row),
        a: None,
        b: None,
        difference: None,
        refused: [None, None],
    };
    match request.content {
        PairContent::Sides => {
            header.a = a.map(|ordinal| side(&asked, ordinal, FRAME));
            header.b = b.map(|ordinal| side(&asked, ordinal, FRAME));
        }
        PairContent::Difference { display } => {
            header.difference = Some(DifferenceHeader {
                plane: plane(request.surface),
                bit_depth: 10,
                display,
                width: 64,
                height: 48,
                frame_width: 64,
                frame_height: 48,
                view: PictureView::Fit,
            });
        }
    }
    built(header)
}

#[test]
fn paired_playback_advances_aligned_rows_and_rejects_stale_or_mismatched_pairs() {
    use studio_domain::compare::{PairClockSource, WaitingSide};

    let (mut pictures, effects) = shown(&alike(0));
    show(&mut pictures, &effects);
    assert!(pictures.can_play());
    assert!(!pictures.is_playing());
    // Clock::Absent on both sides reports an explicit 30 fps assumption.
    assert_eq!(
        pictures.clock_source(),
        Some(PairClockSource::AssumedRate {
            rate: ASSUMED_PLAYBACK_RATE
        })
    );

    let (gen1, req1) = asked_play(&pictures.input(Input::PlayPause));
    assert!(pictures.is_playing());
    assert_eq!(req1.from, 0);

    // Buffering status updates for active generation; stale generation is ignored.
    pictures.playback_status(
        gen1,
        1,
        PairPlaybackState::Buffering {
            waiting_for: WaitingSide::SideB,
        },
        1,
        0,
    );
    assert_eq!(
        pictures.playback_state(),
        Some(PairPlaybackState::Buffering {
            waiting_for: WaitingSide::SideB,
        })
    );
    pictures.playback_status(gen1 + 99, 1, PairPlaybackState::Playing, 9, 9);
    assert_eq!(pictures.playback_counts(), (1, 0));

    // Aligned pair for row 1 advances the selected row without restarting playback.
    assert_eq!(
        pictures.pictures(play_answer(&req1, 1, Some(1), Some(1))),
        []
    );
    assert_eq!(
        pictures.position(),
        Some(Position {
            a: Some(1),
            b: Some(1),
        })
    );
    assert!(pictures.picture_bytes() <= studio_domain::compare::MAX_PAIR_BYTES as usize);

    // Switching Single <-> Wipe and moving the wipe line keeps the same ComparePlay generation.
    assert_eq!(pictures.input(mode(Mode::Wipe, &pictures)), []);
    assert_eq!(pictures.input(Input::Wipe(300)), []);
    assert!(pictures.is_playing());

    // Stale generation answer is ignored.
    let mut stale = play_answer(&req1, 2, Some(2), Some(2));
    stale.generation = gen1 - 1;
    assert_eq!(pictures.pictures(stale), []);
    assert_eq!(
        pictures.position(),
        Some(Position {
            a: Some(1),
            b: Some(1),
        })
    );

    // Misaligned ordinals A(2)/B(1) for row 2 are rejected immediately: never displayed.
    let effects = pictures.pictures(play_answer(&req1, 2, Some(2), Some(1)));
    assert!(!pictures.is_playing());
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::Send(_, Command::StopPlayback)))
    );
    assert_eq!(view(&pictures).stage, Stage::Unavailable);
}

#[test]
fn paired_playback_coalesces_seeks_invalidates_policy_reads_samples_on_pause_and_releases_when_hidden()
 {
    let (mut pictures, effects) = shown(&alike(0));
    show(&mut pictures, &effects);
    // Select a sample before playing so pausing reads exact native values.
    let _ = pictures.input(Input::Sample(Some(10), Some(12)));
    let (gen1, req1) = asked_play(&pictures.input(Input::PlayPause));
    assert_eq!(req1.from, 0);

    // Rapid seeks coalesce by issuing increasing ComparePlay generations.
    let (gen2, req2) = asked_play(&pictures.input(Input::Seek(3)));
    let (gen3, req3) = asked_play(&pictures.input(Input::Seek(2)));
    assert!(gen3 > gen2 && gen2 > gen1);
    assert_eq!(req2.from, 3);
    assert_eq!(req3.from, 2);

    // Answer from superseded seek generation is ignored.
    assert_eq!(
        pictures.pictures(play_answer(&req1, 1, Some(1), Some(1))),
        []
    );
    assert_eq!(
        pictures.pictures(play_answer(&req3, 2, Some(2), Some(2))),
        []
    );
    assert_eq!(
        pictures.position(),
        Some(Position {
            a: Some(2),
            b: Some(2),
        })
    );

    // Switching to Difference restarts playback with a new generation and StopBeforeUnmatched policy.
    let (gen4, req4) = asked_play(&pictures.input(mode(Mode::Difference, &pictures)));
    assert!(gen4 > gen3);
    assert_eq!(
        req4.policy.tail,
        studio_domain::compare::UnmatchedTailPolicy::StopBeforeUnmatched
    );
    assert_eq!(
        pictures.pictures(play_answer(&req4, 2, Some(2), Some(2))),
        []
    );

    // Pause stops playback; once ComparePlaybackEnded arrives, exact sample readout fires immediately.
    let pause_effects = pictures.input(Input::PlayPause);
    assert!(!pictures.is_playing());
    assert!(
        pause_effects
            .iter()
            .any(|effect| matches!(effect, Effect::Send(id, Command::StopPlayback) if *id == gen4))
    );
    let end_effects = pictures.playback_ended(gen4, Some(2), PairPlaybackEndReason::Stopped, 1, 0);
    assert!(
        end_effects.iter().any(|effect| matches!(
            effect,
            Effect::Send(
                _,
                Command::CompareSample {
                    a: Some(PairedOutput { ordinal: 2, .. }),
                    b: Some(PairedOutput { ordinal: 2, .. }),
                    point: SamplePoint {
                        plane: SamplePlane::Y,
                        x: 10,
                        y: 12,
                    },
                    difference: true,
                    ..
                }
            )
        )),
        "expected exact CompareSample readout after pause, got {end_effects:?}"
    );

    // Restart playback, then hide window: stops playback and releases process with zero pictures kept.
    let (gen5, _) = asked_play(&pictures.input(Input::PlayPause));
    assert!(gen5 > gen4 && pictures.is_playing());
    let hide_effects = pictures.input(Input::Visible(false));
    assert!(!pictures.is_playing());
    assert_eq!(pictures.picture_bytes(), 0);
    assert_eq!(hide_effects, [Effect::Release]);

    // Restoring window resumes paused single-row view without auto-playing.
    let show_effects = pictures.input(Input::Visible(true));
    assert!(!pictures.is_playing());
    let _ = asked(&show_effects);

    // Operating-point / session change stops active playback cleanly.
    let _ = asked_play(&pictures.input(Input::PlayPause));
    assert!(pictures.is_playing());
    let _ = pictures.sync(Some(&alike(1)), true, &ChangedFiles::default());
    assert!(!pictures.is_playing());
}

#[test]
fn playback_view_exposes_controls_assumed_rate_buffering_and_stop_reason() {
    use studio_domain::compare::WaitingSide;

    let (mut pictures, effects) = shown(&alike(0));
    show(&mut pictures, &effects);
    let paused = view(&pictures);
    assert!(paused.can_play);
    assert!(!paused.playing);
    assert!(!paused.buffering);
    assert!(!paused.playback_problem);
    assert!(
        paused.playback_status.contains("30 fps"),
        "{}",
        paused.playback_status
    );

    let (gen1, req1) = asked_play(&pictures.input(Input::PlayPause));
    let playing = view(&pictures);
    assert!(playing.playing);
    assert!(!playing.buffering);
    assert!(playing.playback_status.contains("assumed 30 fps"));
    assert!(playing.spoken.contains("Playing paired outputs"));

    pictures.playback_status(
        gen1,
        1,
        PairPlaybackState::Buffering {
            waiting_for: WaitingSide::SideB,
        },
        1,
        1,
    );
    let buffering = view(&pictures);
    assert!(buffering.buffering);
    assert!(buffering.playback_problem);
    assert!(
        buffering.playback_status.contains("Buffering side B")
            && buffering.playback_status.contains("1 late pair skipped"),
        "{}",
        buffering.playback_status
    );
    assert!(buffering.spoken.contains("Buffering side B"));

    let _ = pictures.pictures(play_answer(&req1, 1, Some(1), Some(1)));
    let _ = pictures.playback_ended(gen1, Some(1), PairPlaybackEndReason::UnmatchedTail, 2, 1);
    let stopped = view(&pictures);
    assert!(!stopped.playing);
    assert!(!stopped.buffering);
    assert!(stopped.playback_problem);
    assert!(
        stopped.playback_status.contains("unmatched row"),
        "{}",
        stopped.playback_status
    );
}

#[test]
fn buffering_and_skips_belong_to_one_playback_generation() {
    use studio_domain::compare::WaitingSide;
    let mut session = alike(0);
    session.a.clock = Clock::constant(studio_domain::job::Rational { num: 25, den: 1 });
    session.edit_setup(|_| {});
    let (mut pictures, effects) = shown(&session);
    show(&mut pictures, &effects);
    let status = view(&pictures).playback_status;
    assert!(
        status.contains("Only rows without A use an assumed 30 fps"),
        "{status}"
    );
    let _ = pictures.input(mode(Mode::Wipe, &pictures));
    let (generation, _) = asked_play(&pictures.input(Input::PlayPause));
    let waiting = PairPlaybackState::Buffering {
        waiting_for: WaitingSide::SideB,
    };
    pictures.playback_status(generation, 1, waiting, 1, 2);
    assert_eq!(pictures.input(Input::Wipe(600)), []);
    let status = view(&pictures).playback_status;
    assert!(
        status.contains("Buffering side B")
            && status.contains("Only rows without A")
            && status.contains("2 late pairs"),
        "{status}"
    );
    let (next, _) = asked_play(&pictures.input(Input::Seek(2)));
    assert!(next > generation);
    pictures.playback_status(generation, 1, waiting, 1, 2);
    assert_eq!(pictures.playback_state(), Some(PairPlaybackState::Playing));
    assert_eq!(pictures.playback_counts(), (0, 0));
    let status = view(&pictures).playback_status;
    assert!(
        status.starts_with("Playing paired outputs.") && !status.contains("skipped"),
        "{status}"
    );
}
