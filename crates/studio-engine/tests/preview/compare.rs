// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Comparison rows from the real preview process: paired pictures, exact
//! sample differences and their refusals.
//!
//! The expected differences come from samples this test writes (Y4M
//! sources) or from `splot-decode` reference output (streams). They never
//! come from the preview worker.

use std::fs;

use studio_domain::compare::{
    DifferenceDisplay, PairContent, PairHeader, PairedOutput, Side as PairSide,
};
use studio_domain::job::WirePath;
use studio_domain::preview::{
    GrainPolicy, PictureFailure, PictureOrigin, PictureSurface, PictureTarget, PictureView,
    SamplePlane, SamplePoint,
};
use studio_domain::protocol::{Command, Event};

use super::super::common::Clip;
use super::super::{BIG, Fallible, NATIVE, Preview, TestResult, source_target};
use super::{I420, IVF_8, IVF_10, target as fixture_target};

const ODD_422: &[u8] =
    include_bytes!("fixtures/syn-3frame-padded-filters-422-134x69-10bit-q150.ivf");
const PLANES: [SamplePlane; 3] = [SamplePlane::Y, SamplePlane::U, SamplePlane::V];
const SURFACES: [PictureSurface; 3] = [PictureSurface::Y, PictureSurface::U, PictureSurface::V];
const ABSOLUTE: PairContent = PairContent::Difference {
    display: DifferenceDisplay {
        signed: false,
        gain: 1,
    },
};

type Side<'a> = Option<(&'a PictureTarget, u64)>;
type Refusal = (PictureFailure, String);
/// The samples of side A and side B and their difference.
type Values = (Option<u16>, Option<u16>, Option<i32>);

struct Rows {
    worker: Preview,
    generation: u64,
    /// The side and the canonical path of the file that the last refusal
    /// named.
    refused: (Option<PairSide>, Option<WirePath>),
}

fn output(side: Side<'_>) -> Option<PairedOutput> {
    side.map(|(target, ordinal)| PairedOutput {
        target: target.clone(),
        ordinal,
    })
}

impl Rows {
    fn open() -> Fallible<Self> {
        Ok(Self {
            worker: Preview::spawn()?,
            generation: 0,
            refused: (None, None),
        })
    }

    fn ask(&mut self, command: impl FnOnce(u64) -> Command) -> Fallible<(Event, Option<Vec<u8>>)> {
        self.generation += 1;
        self.worker
            .send(self.generation, command(self.generation))?;
        let (answer, pixels) = self.worker.picture_answer(self.generation)?;
        assert_eq!(answer.request_id, self.generation);
        Ok((answer.body, pixels))
    }

    fn pictures(
        &mut self,
        a: Side<'_>,
        b: Side<'_>,
        surface: PictureSurface,
        content: PairContent,
        view: PictureView,
    ) -> Fallible<Result<(PairHeader, Vec<u8>), Refusal>> {
        let (event, pixels) = self.ask(|generation| Command::ComparePictures {
            generation,
            a: output(a),
            b: output(b),
            grain: GrainPolicy::Apply,
            surface,
            content,
            view,
            size: BIG,
        })?;
        match event {
            Event::ComparePictures { pictures } => {
                assert_eq!(pictures.generation, self.generation);
                Ok(Ok((pictures, pixels.ok_or("missing pixels")?)))
            }
            Event::PictureUnavailable {
                generation,
                code,
                message,
                side,
                file,
            } => {
                assert_eq!(generation, self.generation);
                assert!(pixels.is_none());
                self.refused = (side, file);
                Ok(Err((code, message)))
            }
            other => Err(format!("unexpected answer {other:?}").into()),
        }
    }

    fn sample(
        &mut self,
        a: Side<'_>,
        b: Side<'_>,
        point: SamplePoint,
        difference: bool,
    ) -> Fallible<Result<Values, Refusal>> {
        let (event, pixels) = self.ask(|generation| Command::CompareSample {
            generation,
            a: output(a),
            b: output(b),
            grain: GrainPolicy::Apply,
            point,
            difference,
        })?;
        assert!(pixels.is_none());
        match event {
            Event::CompareSample {
                generation,
                point: answered,
                a,
                b,
                difference,
            } => {
                assert_eq!((generation, answered), (self.generation, point));
                Ok(Ok((a, b, difference)))
            }
            Event::PictureUnavailable {
                generation,
                code,
                message,
                side,
                file,
            } => {
                assert_eq!(generation, self.generation);
                self.refused = (side, file);
                Ok(Err((code, message)))
            }
            other => Err(format!("unexpected answer {other:?}").into()),
        }
    }
}

const fn point(plane: SamplePlane, x: usize, y: usize) -> SamplePoint {
    // The planes of these tests are far smaller than `u32::MAX`.
    #[allow(clippy::cast_possible_truncation)]
    SamplePoint {
        plane,
        x: x as u32,
        y: y as u32,
    }
}

/// The byte of an absolute difference at amplification 1.
fn absolute_byte(difference: i32, depth: u32) -> u8 {
    let max = (1_u32 << depth) - 1;
    u8::try_from((difference.unsigned_abs() * 255 * 2 + max) / (2 * max)).unwrap_or(u8::MAX)
}

fn code<T>(answer: Result<T, Refusal>) -> Option<PictureFailure> {
    answer.err().map(|refusal| refusal.0)
}

/// Every coordinate of a small plane, so each edge and corner is read.
fn coordinates((width, height): (usize, usize)) -> impl Iterator<Item = (usize, usize)> {
    (0..height).flat_map(move |y| (0..width).map(move |x| (x, y)))
}

#[test]
fn known_patterns_give_exact_differences_at_edges_and_in_chroma() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut rows = Rows::open()?;
    // Odd sizes: the last luma column and row have chroma that 4:2:0 and
    // 4:2:2 round up.
    for colorspace in ["420", "420p10", "422p10", "444"] {
        let clip = Clip::new(13, 7, colorspace, 3);
        let depth = clip.depth();
        let (a, b) = (
            dir.path().join(format!("{colorspace}-a.y4m")),
            dir.path().join(format!("{colorspace}-b.y4m")),
        );
        clip.write(&a)?;
        clip.write(&b)?;
        let (a, b) = (source_target(&a), source_target(&b));
        let mut signs = [false; 3];
        for (fa, fb) in [(0, 2), (1, 1), (2, 0)] {
            let (sa, sb) = (clip.samples(fa), clip.samples(fb));
            let (ra, rb) = (Some((&a, fa as u64)), Some((&b, fb as u64)));
            for (index, plane) in PLANES.into_iter().enumerate() {
                let (width, height) = clip.planes()[index];
                let expected = |x: usize, y: usize| {
                    let at = y * width + x;
                    (sa[index][at], sb[index][at])
                };
                for (x, y) in coordinates((width, height)) {
                    let (va, vb) = expected(x, y);
                    let exact = i32::from(vb) - i32::from(va);
                    assert_eq!(
                        rows.sample(ra, rb, point(plane, x, y), true)?,
                        Ok((Some(va), Some(vb), Some(exact))),
                        "{colorspace} {plane:?} ({x}, {y}) frames {fa} and {fb}"
                    );
                    signs[usize::try_from(exact.signum() + 1)?] = true;
                }
                // One past each edge is outside the plane.
                for outside in [point(plane, width, 0), point(plane, 0, height)] {
                    let refused = rows.sample(ra, rb, outside, true)?;
                    assert_eq!(refused.err().map(|e| e.0), Some(PictureFailure::OutOfRange));
                }
                // The difference picture shows the same exact values.
                let (header, pixels) = rows
                    .pictures(ra, rb, SURFACES[index], ABSOLUTE, NATIVE)?
                    .map_err(|e| e.1)?;
                let shown = header.difference.ok_or("no difference header")?;
                assert!(header.a.is_none() && header.b.is_none());
                assert_eq!(
                    (shown.plane, u32::from(shown.bit_depth)),
                    (plane, depth),
                    "{colorspace}"
                );
                assert_eq!(
                    (shown.frame_width as usize, shown.frame_height as usize),
                    (width, height)
                );
                assert_eq!(
                    (usize::from(shown.width), usize::from(shown.height)),
                    (width, height)
                );
                let want: Vec<u8> = coordinates((width, height))
                    .flat_map(|(x, y)| {
                        let (va, vb) = expected(x, y);
                        [absolute_byte(i32::from(vb) - i32::from(va), depth); 3]
                    })
                    .collect();
                assert_eq!(pixels, want, "{colorspace} {plane:?} frames {fa} and {fb}");
            }
        }
        assert_eq!(signs, [true; 3], "{colorspace}: negative, zero, positive");
    }
    rows.worker.finish()
}

#[test]
fn stream_differences_match_reference_output_at_both_depths() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut rows = Rows::open()?;
    for fixture in [&IVF_8, &IVF_10] {
        let a = fixture.write(dir.path(), 1)?;
        let copy = dir.path().join(format!("b-{}", fixture.name));
        fs::write(&copy, fixture.input)?;
        let b = fixture_target(&copy, 2)?;
        for (oa, ob) in [(0, 3), (2, 2), (3, 1)] {
            let (pa, pb) = (fixture.planes(oa)?, fixture.planes(ob)?);
            let (ra, rb) = (Some((&a, oa)), Some((&b, ob)));
            // Both sides of the row are the reference decoded pictures of their own outputs.
            let (header, pixels) = rows
                .pictures(ra, rb, PictureSurface::Rgb, PairContent::Sides, NATIVE)?
                .map_err(|e| e.1)?;
            let (ha, hb) = (header.a.ok_or("no side A")?, header.b.ok_or("no side B")?);
            assert!(header.difference.is_none());
            for (side, ordinal) in [(&ha, oa), (&hb, ob)] {
                assert_eq!(side.origin, PictureOrigin::Document);
                assert_eq!((side.frame, side.generation), (ordinal, rows.generation));
                assert_eq!(side.output.ok_or("no output identity")?.ordinal, ordinal);
            }
            let (first, second) = pixels.split_at(ha.payload_len().ok_or("size")? as usize);
            assert_eq!(first, fixture.rgb(oa)?, "{} side A", fixture.name);
            assert_eq!(second, fixture.rgb(ob)?, "{} side B", fixture.name);
            for (index, plane) in PLANES.into_iter().enumerate() {
                let (width, height) = I420[index];
                let exact = |x: usize, y: usize| {
                    let at = y * width + x;
                    i32::from(pb[index][at]) - i32::from(pa[index][at])
                };
                for (x, y) in [
                    (0, 0),
                    (width - 1, 0),
                    (0, height - 1),
                    (width - 1, height - 1),
                ] {
                    let at = y * width + x;
                    assert_eq!(
                        rows.sample(ra, rb, point(plane, x, y), true)?,
                        Ok((Some(pa[index][at]), Some(pb[index][at]), Some(exact(x, y)))),
                        "{} {plane:?} ({x}, {y})",
                        fixture.name
                    );
                }
                let (header, pixels) = rows
                    .pictures(ra, rb, SURFACES[index], ABSOLUTE, NATIVE)?
                    .map_err(|e| e.1)?;
                assert_eq!(
                    header.difference.map(|d| (d.plane, d.bit_depth)),
                    Some((plane, fixture.depth))
                );
                let want: Vec<u8> = coordinates((width, height))
                    .flat_map(|(x, y)| [absolute_byte(exact(x, y), u32::from(fixture.depth)); 3])
                    .collect();
                assert_eq!(pixels, want, "{} {plane:?}", fixture.name);
                if oa == ob {
                    assert!(pixels.iter().all(|byte| *byte == 0));
                }
            }
        }
    }
    rows.worker.finish()
}

#[test]
fn the_amplification_changes_the_picture_and_not_the_values() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut rows = Rows::open()?;
    let a = IVF_10.write(dir.path(), 1)?;
    let copy = dir.path().join("b.ivf");
    fs::write(&copy, IVF_10.input)?;
    let b = fixture_target(&copy, 2)?;
    let (ra, rb) = (Some((&a, 0)), Some((&b, 3)));
    let (pa, pb) = (IVF_10.planes(0)?, IVF_10.planes(3)?);
    let exact: Vec<i32> = pa[0]
        .iter()
        .zip(&pb[0])
        .map(|(a, b)| i32::from(*b) - i32::from(*a))
        .collect();
    assert!(exact.iter().any(|d| *d > 0) && exact.iter().any(|d| *d < 0));
    let mut grey = |signed, gain| -> Fallible<Vec<u8>> {
        let content = PairContent::Difference {
            display: DifferenceDisplay { signed, gain },
        };
        let (header, pixels) = rows
            .pictures(ra, rb, PictureSurface::Y, content, NATIVE)?
            .map_err(|e| e.1)?;
        assert_eq!(
            header.difference.map(|d| d.display),
            Some(DifferenceDisplay { signed, gain })
        );
        Ok(pixels.iter().step_by(3).copied().collect())
    };
    let (plain, amplified) = (grey(true, 1)?, grey(true, 64)?);
    for ((difference, plain), amplified) in exact.iter().zip(&plain).zip(&amplified) {
        // Mid grey is zero. A lighter pixel means side B is larger. At ×1 a
        // small 10-bit difference can round to mid grey.
        match difference.signum() {
            0 => assert_eq!((*plain, *amplified), (128, 128)),
            1 => assert!(*plain >= 128 && *amplified > 128 && amplified >= plain),
            _ => assert!(*plain <= 128 && *amplified < 128 && amplified <= plain),
        }
    }
    // The sample values are the same after any amplification.
    let at = exact.iter().position(|d| *d != 0).ok_or("no difference")?;
    let read = rows.sample(ra, rb, point(SamplePlane::Y, at % 64, at / 64), true)?;
    assert_eq!(
        read,
        Ok((Some(pa[0][at]), Some(pb[0][at]), Some(exact[at])))
    );
    // An amplification outside the range is refused.
    for gain in [0, 65] {
        let content = PairContent::Difference {
            display: DifferenceDisplay { signed: true, gain },
        };
        let refused = rows.pictures(ra, rb, PictureSurface::Y, content, NATIVE)?;
        assert_eq!(
            refused.err().map(|e| e.0),
            Some(PictureFailure::InvalidRequest)
        );
    }
    rows.worker.finish()
}

#[test]
fn chroma_edges_of_an_odd_four_two_two_stream_agree_with_single_samples() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("odd-a.ivf");
    fs::write(&path, ODD_422)?;
    let a = fixture_target(&path, 1)?;
    let path = dir.path().join("odd-b.ivf");
    fs::write(&path, ODD_422)?;
    let b = fixture_target(&path, 2)?;
    let mut rows = Rows::open()?;
    let (ra, rb) = (Some((&a, 0)), Some((&b, 2)));
    // 134 x 69 luma. 4:2:2 chroma is 67 x 69.
    let points = [
        point(SamplePlane::Y, 133, 68),
        point(SamplePlane::U, 66, 68),
        point(SamplePlane::V, 66, 0),
        point(SamplePlane::U, 0, 68),
    ];
    for at in points {
        let (va, vb, difference) = rows.sample(ra, rb, at, true)?.map_err(|e| e.1)?;
        // The single-picture sample path has its own reference checks.
        let mut single = |target: &PictureTarget, ordinal| -> Fallible<u16> {
            let (event, _) = rows.ask(|generation| Command::PictureSample {
                generation,
                target: target.clone(),
                ordinal,
                grain: GrainPolicy::Apply,
                point: at,
            })?;
            match event {
                Event::PictureSample { color, .. } => {
                    Ok(color.code(at.plane).ok_or("missing code")?)
                }
                other => Err(format!("unexpected answer {other:?}").into()),
            }
        };
        let (sa, sb) = (single(&a, 0)?, single(&b, 2)?);
        assert_eq!((va, vb), (Some(sa), Some(sb)), "{at:?}");
        assert_eq!(difference, Some(i32::from(sb) - i32::from(sa)), "{at:?}");
    }
    for outside in [point(SamplePlane::U, 67, 0), point(SamplePlane::Y, 134, 0)] {
        let refused = rows.sample(ra, rb, outside, true)?;
        assert_eq!(refused.err().map(|e| e.0), Some(PictureFailure::OutOfRange));
    }
    rows.worker.finish()
}

#[test]
fn incompatible_and_missing_sides_are_refused_and_never_subtracted() -> TestResult {
    let dir = tempfile::tempdir()?;
    let eight = IVF_8.write(dir.path(), 1)?;
    let ten = IVF_10.write(dir.path(), 2)?;
    let path = dir.path().join("odd.ivf");
    fs::write(&path, ODD_422)?;
    let odd = fixture_target(&path, 3)?;
    let mut rows = Rows::open()?;
    let origin = point(SamplePlane::Y, 0, 0);

    // Two depths, one size: both pictures are shown, no sample is subtracted.
    let (ra, rb) = (Some((&eight, 0)), Some((&ten, 0)));
    let shown = rows.pictures(ra, rb, PictureSurface::Y, PairContent::Sides, NATIVE)?;
    assert!(shown.is_ok_and(|(header, _)| header.a.is_some() && header.b.is_some()));
    let refused = rows.pictures(ra, rb, PictureSurface::Y, ABSOLUTE, NATIVE)?;
    assert_eq!(code(refused), Some(PictureFailure::Unsupported));
    assert_eq!(
        code(rows.sample(ra, rb, origin, true)?),
        Some(PictureFailure::Unsupported)
    );
    let apart = rows.sample(ra, rb, origin, false)?.map_err(|e| e.1)?;
    assert_eq!(apart.0, Some(IVF_8.planes(0)?[0][0]));
    assert_eq!(apart.1, Some(IVF_10.planes(0)?[0][0]));
    assert_eq!(apart.2, None);

    // Two sizes at one depth.
    let (ra, rb) = (Some((&ten, 0)), Some((&odd, 0)));
    let refused = rows.pictures(ra, rb, PictureSurface::Y, ABSOLUTE, NATIVE)?;
    assert_eq!(code(refused), Some(PictureFailure::Unsupported));
    assert_eq!(
        code(rows.sample(ra, rb, origin, true)?),
        Some(PictureFailure::Unsupported)
    );

    // A row with one side has one picture and no difference.
    let (header, pixels) = rows
        .pictures(None, rb, PictureSurface::Rgb, PairContent::Sides, NATIVE)?
        .map_err(|e| e.1)?;
    assert!(header.a.is_none() && header.difference.is_none());
    let side = header.b.ok_or("no side B")?;
    assert_eq!(pixels.len(), side.payload_len().ok_or("size")? as usize);
    assert_eq!((side.frame_width, side.frame_height), (134, 69));
    let refused = rows.pictures(None, rb, PictureSurface::Y, ABSOLUTE, NATIVE)?;
    assert_eq!(code(refused), Some(PictureFailure::InvalidRequest));
    // The RGB surface is not a plane of samples.
    let both = (Some((&ten, 0)), Some((&ten, 1)));
    let refused = rows.pictures(both.0, both.1, PictureSurface::Rgb, ABSOLUTE, NATIVE)?;
    assert_eq!(code(refused), Some(PictureFailure::InvalidRequest));
    assert_eq!(
        code(rows.sample(ra, None, origin, true)?),
        Some(PictureFailure::InvalidRequest)
    );
    assert_eq!(
        rows.sample(ra, None, origin, false)?.map_err(|e| e.1)?,
        (Some(IVF_10.planes(0)?[0][0]), None, None)
    );
    let nothing = rows.pictures(None, None, PictureSurface::Rgb, PairContent::Sides, NATIVE)?;
    assert_eq!(code(nothing), Some(PictureFailure::InvalidRequest));
    assert_eq!(
        code(rows.sample(None, None, origin, false)?),
        Some(PictureFailure::InvalidRequest)
    );

    // An output after the last one is named with its side. It is not
    // replaced by another output, and side A is still shown.
    let missing = Some((&ten, IVF_10.outputs));
    let (header, pixels) = rows
        .pictures(
            Some((&ten, 0)),
            missing,
            PictureSurface::Rgb,
            PairContent::Sides,
            NATIVE,
        )?
        .map_err(|e| e.1)?;
    let side = header.a.ok_or("no side A")?;
    assert_eq!(pixels.len(), side.payload_len().ok_or("size")? as usize);
    assert!(header.b.is_none());
    let [None, Some(refusal)] = &header.refused else {
        return Err(format!("{:?}", header.refused).into());
    };
    assert_eq!(refusal.code, PictureFailure::OutOfRange);
    assert!(
        refusal.message.starts_with("Side B: "),
        "{}",
        refusal.message
    );
    // A row with no picture at all is refused as a whole.
    let none = rows.pictures(
        None,
        missing,
        PictureSurface::Rgb,
        PairContent::Sides,
        NATIVE,
    )?;
    assert_eq!(code(none), Some(PictureFailure::OutOfRange));
    rows.worker.finish()
}

/// Changes one byte in place and restores the modification time.
#[cfg(unix)]
fn corrupt(path: &std::path::Path) -> TestResult {
    use std::io::Write as _;
    let old = fs::metadata(path)?;
    let mut writer = fs::OpenOptions::new().write(true).open(path)?;
    writer.write_all(b"X")?;
    writer.set_times(fs::FileTimes::new().set_modified(old.modified()?))?;
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_changed_side_is_refused_even_when_its_picture_is_cached() -> TestResult {
    let dir = tempfile::tempdir()?;
    let a = IVF_10.write(dir.path(), 1)?;
    let copy = dir.path().join("b.ivf");
    fs::write(&copy, IVF_10.input)?;
    let b = fixture_target(&copy, 2)?;
    let mut rows = Rows::open()?;
    let (ra, rb) = (Some((&a, 1)), Some((&b, 1)));
    let sides = PairContent::Sides;
    assert!(
        rows.pictures(ra, rb, PictureSurface::Rgb, sides, NATIVE)?
            .is_ok()
    );
    assert!(
        rows.sample(ra, rb, point(SamplePlane::Y, 0, 0), true)?
            .is_ok()
    );

    corrupt(&copy)?;
    let changed_b = (Some(PairSide::B), super::super::common::key(&copy));
    // The picture of side B is in the cache and its samples are decoded.
    for _ in 0..2 {
        let refused = rows.pictures(ra, rb, PictureSurface::Rgb, sides, NATIVE)?;
        let (failure, message) = refused.err().ok_or("a changed file was shown")?;
        assert_eq!(failure, PictureFailure::SourceChanged);
        assert!(message.starts_with("Side B: "), "{message}");
        assert_eq!(rows.refused, changed_b);
        let refused = rows.sample(ra, rb, point(SamplePlane::Y, 0, 0), true)?;
        assert_eq!(
            refused.err().map(|e| e.0),
            Some(PictureFailure::SourceChanged)
        );
        assert_eq!(rows.refused, changed_b);
        let refused = rows.pictures(ra, rb, PictureSurface::Y, ABSOLUTE, NATIVE)?;
        assert_eq!(
            refused.err().map(|e| e.0),
            Some(PictureFailure::SourceChanged)
        );
        // A refusal of side A does not hide the change of side B.
        let missing = Some((&a, IVF_10.outputs));
        let refused = rows.pictures(missing, rb, PictureSurface::Rgb, sides, NATIVE)?;
        assert_eq!(
            refused.err().map(|e| e.0),
            Some(PictureFailure::SourceChanged)
        );
    }
    // Side A is still valid by itself.
    assert!(
        rows.pictures(ra, None, PictureSurface::Rgb, sides, NATIVE)?
            .is_ok()
    );
    rows.worker.finish()
}

/// Side A renders from its file, not from the cache. Side B changed before
/// its first read. The change still ends the whole row: no picture of side A
/// is answered beside it.
#[cfg(unix)]
#[test]
fn a_changed_side_ends_the_row_after_the_other_side_rendered() -> TestResult {
    let dir = tempfile::tempdir()?;
    let a = IVF_10.write(dir.path(), 1)?;
    let copy = dir.path().join("b.ivf");
    fs::write(&copy, IVF_10.input)?;
    let b = fixture_target(&copy, 2)?;
    corrupt(&copy)?;
    let mut rows = Rows::open()?;
    let refused = rows.pictures(
        Some((&a, 1)),
        Some((&b, 1)),
        PictureSurface::Rgb,
        PairContent::Sides,
        NATIVE,
    )?;
    let (failure, message) = refused.err().ok_or("a changed file was shown")?;
    assert_eq!(failure, PictureFailure::SourceChanged);
    assert!(message.starts_with("Side B: "), "{message}");
    assert_eq!(
        rows.refused,
        (Some(PairSide::B), super::super::common::key(&copy))
    );
    rows.worker.finish()
}

#[test]
fn a_newer_row_supersedes_older_rows_and_answers_stay_in_order() -> TestResult {
    let dir = tempfile::tempdir()?;
    let a = IVF_8.write(dir.path(), 1)?;
    let copy = dir.path().join("b.ivf");
    fs::write(&copy, IVF_8.input)?;
    let b = fixture_target(&copy, 2)?;
    let mut worker = Preview::spawn()?;
    // Twenty rows at once: the outputs go back and forth, so most rows need
    // a decode from the start of both files.
    let rows: Vec<(u64, u64)> = (0..20_u64)
        .map(|n| ((n * 3) % 4, (n * 5 + 1) % 4))
        .collect();
    for (n, (oa, ob)) in rows.iter().enumerate() {
        let generation = n as u64 + 1;
        worker.send(
            generation,
            Command::ComparePictures {
                generation,
                a: output(Some((&a, *oa))),
                b: output(Some((&b, *ob))),
                grain: GrainPolicy::Apply,
                surface: PictureSurface::Rgb,
                content: PairContent::Sides,
                view: PictureView::Fit,
                size: BIG,
            },
        )?;
    }
    let last = rows.len() as u64;
    let mut newest = 0;
    while newest < last {
        let (envelope, pixels) = worker.next()?;
        let Event::ComparePictures { pictures } = envelope.body else {
            assert!(
                matches!(envelope.body, Event::PictureProgress { .. }),
                "unexpected answer {:?}",
                envelope.body
            );
            continue;
        };
        // No answer of an older row follows a newer one, and the two
        // pictures of an answer are the outputs that its row named.
        assert!(pictures.generation > newest);
        newest = pictures.generation;
        assert_eq!(envelope.request_id, newest);
        let (oa, ob) = rows[usize::try_from(newest - 1)?];
        let (ha, hb) = (
            pictures.a.ok_or("no side A")?,
            pictures.b.ok_or("no side B")?,
        );
        assert_eq!((ha.frame, hb.frame), (oa, ob));
        assert_eq!((ha.generation, hb.generation), (newest, newest));
        let pixels = pixels.ok_or("missing pixels")?;
        let (first, second) = pixels.split_at(ha.payload_len().ok_or("size")? as usize);
        assert_eq!(first, IVF_8.rgb(oa)?);
        assert_eq!(second, IVF_8.rgb(ob)?);
    }
    // A single picture after the rows still works.
    let (header, _) = worker.frame(last + 1, &a, 0)?;
    assert_eq!(header.frame, 0);
    worker.finish()
}

/// Generates the deterministic `c05-paired-clock` vector: `frames` 64x48
/// YUV420 outputs with a moving numbered marker at `(n * 4, 8)` and exact
/// `30:1` (`1/30` s) timestamps at 8-bit (`ten_bit == false`) or 10-bit.
fn c05_paired_clock_y4m(frames: usize, ten_bit: bool) -> (Vec<u8>, Vec<u16>) {
    let (w, h) = (64_usize, 48_usize);
    let (cw, ch) = (w / 2, h / 2);
    let cs = if ten_bit { "420p10" } else { "420" };
    let mut bytes =
        format!("YUV4MPEG2 W{w} H{h} F30:1 Ip A1:1 C{cs} XCOLORRANGE=LIMITED\n").into_bytes();
    let shift = if ten_bit { 2 } else { 0 };
    let mut marker_values = Vec::with_capacity(frames);
    for n in 0..frames {
        bytes.extend_from_slice(b"FRAME\n");
        let mx = n * 4;
        let my = 8_usize;
        let marker = u16::try_from((180 + n * 6) << shift).unwrap_or(0);
        marker_values.push(marker);
        for y in 0..h {
            for x in 0..w {
                let in_marker = x >= mx && x < mx + 4 && y >= my && y < my + 4;
                let v = if in_marker {
                    marker
                } else {
                    u16::try_from((20 + ((x * 2 + y + n * 9) % 140)) << shift).unwrap_or(0)
                };
                if ten_bit {
                    bytes.extend_from_slice(&v.to_le_bytes());
                } else {
                    bytes.push(u8::try_from(v).unwrap_or(0));
                }
            }
        }
        for (offset, plane_seed) in [(0_usize, 110_usize), (1, 130)] {
            for y in 0..ch {
                for x in 0..cw {
                    let v =
                        u16::try_from((plane_seed + (x + y + n * 3 + offset * 7) % 30) << shift)
                            .unwrap_or(0);
                    if ten_bit {
                        bytes.extend_from_slice(&v.to_le_bytes());
                    } else {
                        bytes.push(u8::try_from(v).unwrap_or(0));
                    }
                }
            }
        }
    }
    (bytes, marker_values)
}

/// Independent `splot-decode` readout of the luma sample at `(x, y)` for
/// output `ordinal` of a 64x48 YUV420 stream at `path`.
fn reference_luma_sample(
    path: &std::path::Path,
    ordinal: usize,
    x: usize,
    y: usize,
    ten_bit: bool,
) -> Fallible<u16> {
    let raw = super::super::common::decode_reference(&fs::read(path)?)?;
    let bytes_per_sample = if ten_bit { 2 } else { 1 };
    let frame_bytes = (64 * 48 + 2 * 32 * 24) * bytes_per_sample;
    let at = ordinal * frame_bytes + (y * 64 + x) * bytes_per_sample;
    let sample = if ten_bit {
        u16::from_le_bytes([
            *raw.get(at).ok_or("missing low byte")?,
            *raw.get(at + 1).ok_or("missing high byte")?,
        ])
    } else {
        u16::from(*raw.get(at).ok_or("missing byte")?)
    };
    Ok(sample)
}

type EmittedPair = (PairHeader, Vec<u8>);
type PlayEnd = (
    Option<u64>,
    studio_domain::compare::PairPlaybackEndReason,
    u64,
    u64,
);

/// Runs `Command::ComparePlay` to completion on `worker` and returns all
/// received `(PairHeader, pixels)` frames plus the terminal summary.
fn drain_compare_play(
    worker: &mut Preview,
    generation: u64,
) -> Fallible<(Vec<EmittedPair>, PlayEnd)> {
    let mut pairs = Vec::new();
    loop {
        let (envelope, pixels) = worker.next()?;
        match envelope.body {
            Event::ComparePictures { pictures } if pictures.generation == generation => {
                let bytes = pixels.ok_or("missing pair pixels")?;
                let expected: u32 = pictures
                    .payload_lens()
                    .ok_or("invalid pair header")?
                    .iter()
                    .sum();
                assert_eq!(bytes.len(), expected as usize);
                assert!(expected <= studio_domain::compare::MAX_PAIR_BYTES);
                pairs.push((pictures, bytes));
            }
            Event::ComparePlaybackStatus { generation: g, .. } if g == generation => {}
            Event::ComparePlaybackEnded {
                generation: g,
                row,
                reason,
                displayed,
                dropped,
            } if g == generation => {
                return Ok((pairs, (row, reason, displayed, dropped)));
            }
            Event::ComparePictures { .. }
            | Event::ComparePlaybackStatus { .. }
            | Event::ComparePlaybackEnded { .. }
            | Event::PictureProgress { .. } => {}
            other => return Err(format!("unexpected event during ComparePlay: {other:?}").into()),
        }
    }
}

/// Converts a native Y sample at `depth` bits to the diagnostic grayscale byte
/// emitted by `PictureSurface::Y`.
fn expected_plane_byte(sample: u16, ten_bit: bool) -> u8 {
    let max = if ten_bit { 1023_u32 } else { 255_u32 };
    u8::try_from((u32::from(sample) * 255 * 2 + max) / (2 * max)).unwrap_or(u8::MAX)
}

/// Required vector `c05-paired-clock` through the real `splot-studio-engine`
/// preview process: 8-bit and 10-bit 10-output ramps at 1/30 s, reordered
/// coded frames, truncated tails (`Sides` and `Difference`), unknown timing
/// (`.obu`), rapid seek coalescing, pause + exact independent sample readout,
/// and clean process reaping on close.
#[test]
#[allow(clippy::too_many_lines)]
fn c05_paired_clock_process_8bit_and_10bit_playback_seek_pause_sample_and_tails() -> TestResult {
    use studio_domain::compare::{
        ASSUMED_PLAYBACK_RATE, AlignmentBasis, Clock, ComparePlayRequest, PairPlaybackEndReason,
        PairPlaybackPolicy, align_by_offset,
    };
    use studio_domain::settings::OutputKind;

    let dir = tempfile::tempdir()?;
    let clock_30 = Clock::constant(ASSUMED_PLAYBACK_RATE);

    for (label, ten_bit, expected_depth) in [("8bit", false, 8_u8), ("10bit", true, 10_u8)] {
        let src_10 = dir.path().join(format!("c05-{label}-10.y4m"));
        let src_8 = dir.path().join(format!("c05-{label}-8.y4m"));
        let (y4m_10, markers_10) = c05_paired_clock_y4m(10, ten_bit);
        let (y4m_8, _) = c05_paired_clock_y4m(8, ten_bit);
        fs::write(&src_10, &y4m_10)?;
        fs::write(&src_8, &y4m_8)?;

        let ivf_10 = dir.path().join(format!("c05-{label}-10.ivf"));
        let ivf_8 = dir.path().join(format!("c05-{label}-8.ivf"));
        let obu_10 = dir.path().join(format!("c05-{label}-10.obu"));
        for (src, dst, kind) in [
            (&src_10, &ivf_10, OutputKind::Ivf),
            (&src_8, &ivf_8, OutputKind::Ivf),
            (&src_10, &obu_10, OutputKind::Av2AnnexB),
        ] {
            let (_, end) = super::super::common::run_job(
                super::super::common::spec(src, dst, kind),
                |_, _| {},
            );
            assert!(
                matches!(end, Event::Completed { .. }),
                "{label} encode failed: {end:?}"
            );
        }

        let target_src = source_target(&src_10);
        let target_ivf_10 = fixture_target(&ivf_10, 1)?;
        let target_ivf_8 = fixture_target(&ivf_8, 2)?;
        let target_obu_10 = fixture_target(&obu_10, 3)?;

        let mut worker = Preview::spawn()?;
        let mut generation = 1_u64;

        // 1. Aligned 10-output Sides playback (source vs AV2 IVF at 1/30 s).
        worker.send(
            generation,
            Command::ComparePlay {
                request: Box::new(ComparePlayRequest {
                    generation,
                    a: target_src.clone(),
                    b: target_ivf_10.clone(),
                    mapping: align_by_offset(10, 10, 0),
                    clock_a: clock_30.clone(),
                    clock_b: clock_30.clone(),
                    basis: AlignmentBasis::Timestamps,
                    assumed_rate: ASSUMED_PLAYBACK_RATE,
                    policy: PairPlaybackPolicy::for_content(PairContent::Sides),
                    from: 0,
                    grain: GrainPolicy::Skip,
                    surface: PictureSurface::Y,
                    content: PairContent::Sides,
                    view: PictureView::Fit,
                    size: BIG,
                }),
            },
        )?;
        let (pairs, (last, reason, displayed, dropped)) =
            drain_compare_play(&mut worker, generation)?;
        assert_eq!(reason, PairPlaybackEndReason::EndOfMapping, "{label}");
        assert_eq!(last, Some(9), "{label}");
        assert!(displayed >= 1 && displayed + dropped <= 10, "{label}");
        for (header, pixels) in &pairs {
            let row = header.row.ok_or("missing row")?;
            let a = header.a.as_ref().ok_or("missing side A")?;
            let b = header.b.as_ref().ok_or("missing side B")?;
            assert_eq!((a.frame, b.frame), (row, row), "{label}: misaligned pair");
            // Verify actual emitted marker pixels on both sides against independent values.
            let a_len = a.payload_len().ok_or("size")? as usize;
            let (pix_a, pix_b) = pixels.split_at(a_len);
            let idx = usize::try_from(row)?;
            let offset = (8 * 64 + idx * 4) * 3;
            let want_a = expected_plane_byte(markers_10[idx], ten_bit);
            let want_b = expected_plane_byte(
                reference_luma_sample(&ivf_10, idx, idx * 4, 8, ten_bit)?,
                ten_bit,
            );
            assert_eq!(
                &pix_a[offset..offset + 3],
                &[want_a; 3],
                "{label}: side A pixels at row {row} did not match marker"
            );
            assert_eq!(
                &pix_b[offset..offset + 3],
                &[want_b; 3],
                "{label}: side B pixels at row {row} did not match reference decode"
            );
        }

        // 2. Truncated tail on side B (8 vs 10): Sides plays unmatched tail with b = None.
        generation += 1;
        worker.send(
            generation,
            Command::ComparePlay {
                request: Box::new(ComparePlayRequest {
                    generation,
                    a: target_src.clone(),
                    b: target_ivf_8.clone(),
                    mapping: align_by_offset(10, 8, 0),
                    clock_a: clock_30.clone(),
                    clock_b: clock_30.clone(),
                    basis: AlignmentBasis::Timestamps,
                    assumed_rate: ASSUMED_PLAYBACK_RATE,
                    policy: PairPlaybackPolicy::for_content(PairContent::Sides),
                    from: 6,
                    grain: GrainPolicy::Skip,
                    surface: PictureSurface::Y,
                    content: PairContent::Sides,
                    view: PictureView::Fit,
                    size: BIG,
                }),
            },
        )?;
        let (pairs, (last, reason, _, _)) = drain_compare_play(&mut worker, generation)?;
        assert_eq!(reason, PairPlaybackEndReason::EndOfMapping, "{label}");
        assert_eq!(last, Some(9), "{label}");
        let (tail_9, pix_9) = pairs
            .iter()
            .find(|(h, _)| h.row == Some(9))
            .ok_or("expected final unmatched tail row 9")?;
        assert_eq!(tail_9.a.as_ref().map(|h| h.frame), Some(9));
        assert!(
            tail_9.b.is_none(),
            "{label}: B(7) must never appear at row 9"
        );
        let off_9 = (8 * 64 + 9 * 4) * 3;
        assert_eq!(
            &pix_9[off_9..off_9 + 3],
            &[expected_plane_byte(markers_10[9], ten_bit); 3],
            "{label}: row 9 side A marker pixels mismatch"
        );
        for (h, _) in pairs.iter().filter(|(h, _)| h.row.is_some_and(|r| r >= 8)) {
            assert_eq!(h.a.as_ref().map(|p| p.frame), h.row, "{label}");
            assert!(
                h.b.is_none(),
                "{label}: B must be absent on unmatched tail row {:?}",
                h.row
            );
        }

        // 3. Truncated tail in Difference mode stops cleanly at row 7 (UnmatchedTail).
        generation += 1;
        worker.send(
            generation,
            Command::ComparePlay {
                request: Box::new(ComparePlayRequest {
                    generation,
                    a: target_src.clone(),
                    b: target_ivf_8.clone(),
                    mapping: align_by_offset(10, 8, 0),
                    clock_a: clock_30.clone(),
                    clock_b: clock_30.clone(),
                    basis: AlignmentBasis::Timestamps,
                    assumed_rate: ASSUMED_PLAYBACK_RATE,
                    policy: PairPlaybackPolicy::for_content(ABSOLUTE),
                    from: 5,
                    grain: GrainPolicy::Skip,
                    surface: PictureSurface::Y,
                    content: ABSOLUTE,
                    view: PictureView::Fit,
                    size: BIG,
                }),
            },
        )?;
        let (pairs, (last, reason, _, _)) = drain_compare_play(&mut worker, generation)?;
        assert_eq!(reason, PairPlaybackEndReason::UnmatchedTail, "{label}");
        assert_eq!(last, Some(7), "{label}");
        for (header, _) in &pairs {
            let diff = header.difference.ok_or("missing difference header")?;
            assert_eq!(diff.bit_depth, expected_depth, "{label}");
            assert!(header.row.is_some_and(|r| r <= 7), "{label}");
        }

        // 4. Unknown timing (Annex B .obu vs .obu, Clock::Absent) uses explicit 30 fps assumption.
        generation += 1;
        worker.send(
            generation,
            Command::ComparePlay {
                request: Box::new(ComparePlayRequest {
                    generation,
                    a: target_obu_10.clone(),
                    b: target_obu_10.clone(),
                    mapping: align_by_offset(10, 10, 0),
                    clock_a: Clock::Absent,
                    clock_b: Clock::Absent,
                    basis: AlignmentBasis::AssumedOffset { offset: 0 },
                    assumed_rate: ASSUMED_PLAYBACK_RATE,
                    policy: PairPlaybackPolicy::for_content(PairContent::Sides),
                    from: 7,
                    grain: GrainPolicy::Skip,
                    surface: PictureSurface::Y,
                    content: PairContent::Sides,
                    view: PictureView::Fit,
                    size: BIG,
                }),
            },
        )?;
        let (pairs, (last, reason, _, _)) = drain_compare_play(&mut worker, generation)?;
        assert_eq!(reason, PairPlaybackEndReason::EndOfMapping, "{label}");
        assert_eq!(last, Some(9), "{label}");
        assert!(
            pairs
                .iter()
                .all(|(h, _)| h.a.as_ref().map(|p| p.frame) == h.row
                    && h.b.as_ref().map(|p| p.frame) == h.row)
        );

        // 5. Rapid seeks coalesce, then pause at output 5 and verify exact native
        // sample readout against independent source and `splot-decode` oracle.
        for target_row in [1_u64, 8, 3, 5] {
            generation += 1;
            worker.send(
                generation,
                Command::ComparePlay {
                    request: Box::new(ComparePlayRequest {
                        generation,
                        a: target_src.clone(),
                        b: target_ivf_10.clone(),
                        mapping: align_by_offset(10, 10, 0),
                        clock_a: clock_30.clone(),
                        clock_b: clock_30.clone(),
                        basis: AlignmentBasis::Timestamps,
                        assumed_rate: ASSUMED_PLAYBACK_RATE,
                        policy: PairPlaybackPolicy::for_content(PairContent::Sides),
                        from: target_row,
                        grain: GrainPolicy::Skip,
                        surface: PictureSurface::Y,
                        content: PairContent::Sides,
                        view: PictureView::Fit,
                        size: BIG,
                    }),
                },
            )?;
        }
        let seek_gen = generation;
        // Wait for output 5 of the final seek generation, then pause immediately.
        loop {
            let (env, _) = worker.next()?;
            match env.body {
                Event::ComparePictures { pictures } if pictures.generation == seek_gen => {
                    assert_eq!(pictures.row, Some(5));
                    assert_eq!(pictures.a.as_ref().map(|p| p.frame), Some(5));
                    assert_eq!(pictures.b.as_ref().map(|p| p.frame), Some(5));
                    break;
                }
                Event::ComparePictures { .. }
                | Event::ComparePlaybackStatus { .. }
                | Event::ComparePlaybackEnded { .. }
                | Event::PictureProgress { .. } => {}
                other => {
                    return Err(format!("unexpected event during rapid seek: {other:?}").into());
                }
            }
        }
        worker.send(seek_gen, Command::StopPlayback)?;
        let (_, (_, reason, _, _)) = drain_compare_play(&mut worker, seek_gen)?;
        assert!(
            matches!(
                reason,
                PairPlaybackEndReason::Stopped | PairPlaybackEndReason::EndOfMapping
            ),
            "{label}: {reason:?}"
        );

        // Read exact native sample at moving marker `(5 * 4, 8)` of output 5.
        generation += 1;
        let sample_point = point(SamplePlane::Y, 20, 8);
        worker.send(
            generation,
            Command::CompareSample {
                generation,
                a: output(Some((&target_src, 5))),
                b: output(Some((&target_ivf_10, 5))),
                grain: GrainPolicy::Skip,
                point: sample_point,
                difference: true,
            },
        )?;
        let (answer, pixels) = worker.picture_answer(generation)?;
        assert!(pixels.is_none());
        let expected_a = markers_10[5];
        let expected_b = reference_luma_sample(&ivf_10, 5, 20, 8, ten_bit)?;
        let expected_diff = i32::from(expected_b) - i32::from(expected_a);
        assert_eq!(
            answer.body,
            Event::CompareSample {
                generation,
                point: sample_point,
                a: Some(expected_a),
                b: Some(expected_b),
                difference: Some(expected_diff),
            },
            "{label}: paused sample readout must match independent oracle"
        );

        worker.finish()?;
    }

    // 6. Reordered coded frames (`syn-frame-sef-families-64x64.ivf`) paired
    // with itself play in display output order, and closing stdin mid-playback
    // reaps the child cleanly.
    let reordered_a = IVF_8.write(dir.path(), 10)?;
    let reordered_copy = dir.path().join("reordered-b.ivf");
    fs::write(&reordered_copy, IVF_8.input)?;
    let reordered_b = fixture_target(&reordered_copy, 11)?;
    let mut worker = Preview::spawn()?;
    worker.send(
        1,
        Command::ComparePlay {
            request: Box::new(ComparePlayRequest {
                generation: 1,
                a: reordered_a.clone(),
                b: reordered_b.clone(),
                mapping: align_by_offset(IVF_8.outputs, IVF_8.outputs, 0),
                clock_a: Clock::Absent,
                clock_b: Clock::Absent,
                basis: AlignmentBasis::AssumedOffset { offset: 0 },
                assumed_rate: ASSUMED_PLAYBACK_RATE,
                policy: PairPlaybackPolicy::for_content(PairContent::Sides),
                from: 0,
                grain: GrainPolicy::Skip,
                surface: PictureSurface::Rgb,
                content: PairContent::Sides,
                view: PictureView::Fit,
                size: BIG,
            }),
        },
    )?;
    let (pairs, (last, reason, _, _)) = drain_compare_play(&mut worker, 1)?;
    assert_eq!(reason, PairPlaybackEndReason::EndOfMapping);
    assert_eq!(last, Some(IVF_8.outputs - 1));
    for (header, pixels) in &pairs {
        let row = header.row.ok_or("missing row")?;
        let a = header.a.as_ref().ok_or("missing side A")?;
        let b = header.b.as_ref().ok_or("missing side B")?;
        assert_eq!((a.frame, b.frame), (row, row));
        let a_len = a.payload_len().ok_or("size")? as usize;
        let (first, second) = pixels.split_at(a_len);
        let expected_rgb = IVF_8.rgb(row)?;
        assert_eq!(first, expected_rgb);
        assert_eq!(second, expected_rgb);
    }

    // Start a slow-cadence playback, observe row 0 so the worker is actively
    // parked on its presentation deadline, then close stdin to verify clean
    // in-flight cancellation and child reaping without hanging.
    worker.send(
        2,
        Command::ComparePlay {
            request: Box::new(ComparePlayRequest {
                generation: 2,
                a: reordered_a,
                b: reordered_b,
                mapping: align_by_offset(IVF_8.outputs, IVF_8.outputs, 0),
                clock_a: Clock::Absent,
                clock_b: Clock::Absent,
                basis: AlignmentBasis::AssumedOffset { offset: 0 },
                assumed_rate: studio_domain::job::Rational { num: 1, den: 1 },
                policy: PairPlaybackPolicy::for_content(PairContent::Sides),
                from: 0,
                grain: GrainPolicy::Skip,
                surface: PictureSurface::Rgb,
                content: PairContent::Sides,
                view: PictureView::Fit,
                size: BIG,
            }),
        },
    )?;
    loop {
        let (env, _) = worker.next()?;
        match env.body {
            Event::ComparePictures { pictures } if pictures.generation == 2 => {
                assert_eq!(pictures.row, Some(0));
                break;
            }
            Event::PictureUnavailable {
                generation: 2,
                code,
                message,
                ..
            } => {
                return Err(
                    format!("generation 2 refused before row 0: {code:?}: {message}").into(),
                );
            }
            Event::ComparePlaybackEnded {
                generation: 2,
                reason,
                ..
            } => {
                return Err(format!("generation 2 ended before row 0: {reason:?}").into());
            }
            Event::ComparePlaybackStatus { .. }
            | Event::ComparePictures { .. }
            | Event::ComparePlaybackEnded { .. }
            | Event::PictureProgress { .. } => {}
            other => return Err(format!("unexpected event waiting for row 0: {other:?}").into()),
        }
    }
    worker.finish()?;
    Ok(())
}
