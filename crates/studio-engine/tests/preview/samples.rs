// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Native sample and display checks against `splot-decode` reference output.

use std::fs;
use std::path::Path;

use studio_domain::job::ChromaLayout;
use studio_domain::preview::scopes::ScopeQuery;
use studio_domain::preview::{
    CanvasInputs, CanvasKey, GrainPolicy, PictureBox, PictureColor, PictureFailure, PictureFrame,
    PictureHeader, PictureOptions, PictureOrigin, PictureSurface, PictureTarget, PictureView,
    SampleColor, SamplePlane, SamplePoint, SampleRect,
};
use studio_domain::protocol::{Command, Event};

use super::{BIG, Fallible, IVF_10, Preview, TestResult, target};

const ODD_422: &[u8] =
    include_bytes!("fixtures/syn-3frame-padded-filters-422-134x69-10bit-q150.ivf");

fn fixture(dir: &Path, document: u64, name: &str, bytes: &[u8]) -> Fallible<PictureTarget> {
    let path = dir.join(name);
    fs::write(&path, bytes)?;
    target(&path, document)
}

struct Viewer {
    worker: Preview,
    generation: u64,
}

impl Viewer {
    fn open() -> Fallible<Self> {
        Ok(Self {
            worker: Preview::spawn()?,
            generation: 0,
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

    fn scope(&mut self, target: &PictureTarget, query: ScopeQuery) -> Fallible<Event> {
        let (event, pixels) = self.ask(|generation| Command::PictureScope {
            generation,
            target: target.clone(),
            query: Box::new(query),
        })?;
        assert!(pixels.is_none());
        Ok(event)
    }

    fn sample(
        &mut self,
        target: &PictureTarget,
        ordinal: u64,
        grain: GrainPolicy,
        point: SamplePoint,
    ) -> Fallible<Result<u16, PictureFailure>> {
        Ok(match self.color(target, ordinal, grain, point)? {
            Ok(color) => Ok(color.code(point.plane).ok_or("missing code")?),
            Err(code) => Err(code),
        })
    }

    fn color(
        &mut self,
        target: &PictureTarget,
        ordinal: u64,
        grain: GrainPolicy,
        point: SamplePoint,
    ) -> Fallible<Result<SampleColor, PictureFailure>> {
        let (event, pixels) = self.ask(|generation| Command::PictureSample {
            generation,
            target: target.clone(),
            ordinal,
            grain,
            point,
        })?;
        assert!(pixels.is_none());
        match event {
            Event::PictureSample {
                generation,
                ordinal: answer_ordinal,
                grain: answer_grain,
                point: answer_point,
                color,
            } => {
                assert_eq!(
                    (generation, answer_ordinal, answer_grain, answer_point),
                    (self.generation, ordinal, grain, point)
                );
                Ok(Ok(color))
            }
            Event::PictureUnavailable {
                generation, code, ..
            } => {
                assert_eq!(generation, self.generation);
                Ok(Err(code))
            }
            other => Err(format!("unexpected sample answer {other:?}").into()),
        }
    }

    fn picture(
        &mut self,
        target: &PictureTarget,
        ordinal: u64,
        surface: PictureSurface,
        grain: GrainPolicy,
        view: PictureView,
        size: PictureBox,
    ) -> Fallible<Result<(PictureHeader, Vec<u8>), PictureFailure>> {
        let options = PictureOptions { surface, grain };
        let (event, pixels) = self.ask(|generation| Command::Picture {
            generation,
            target: target.clone(),
            frame: PictureFrame::Index { index: ordinal },
            view,
            options,
            size,
        })?;
        match event {
            Event::Picture { picture } => {
                assert_eq!(
                    (picture.generation, picture.frame, picture.options),
                    (self.generation, ordinal, options)
                );
                assert_eq!(
                    picture.output.ok_or("missing output identity")?.ordinal,
                    ordinal
                );
                Ok(Ok((picture, pixels.ok_or("missing pixels")?)))
            }
            Event::PictureUnavailable {
                generation, code, ..
            } => {
                assert_eq!(generation, self.generation);
                assert!(pixels.is_none());
                Ok(Err(code))
            }
            other => Err(format!("unexpected picture answer {other:?}").into()),
        }
    }
}

const fn point(plane: SamplePlane, x: u32, y: u32) -> SamplePoint {
    SamplePoint { plane, x, y }
}

const fn rect(x: u32, y: u32, width: u32, height: u32) -> SampleRect {
    SampleRect {
        x,
        y,
        width,
        height,
    }
}

#[test]
#[allow(clippy::too_many_lines)]
fn visible_plane_edges_match_reference_at_both_depths() -> TestResult {
    use ChromaLayout::{Monochrome, Yuv420, Yuv422, Yuv444};
    use SamplePlane::{U, V, Y};

    let dir = tempfile::tempdir()?;
    let mono = fixture(
        dir.path(),
        1,
        "mono.ivf",
        include_bytes!("fixtures/syn-luma-palette2-row-mono-16x16-q0.ivf"),
    )?;
    let yuv420 = IVF_10.write(dir.path(), 2)?;
    let yuv422 = fixture(dir.path(), 3, "422.ivf", ODD_422)?;
    let yuv444 = fixture(
        dir.path(),
        4,
        "444.ivf",
        include_bytes!("fixtures/syn-mrl-padded-444-67x67-10bit-q120.ivf"),
    )?;
    let cases = [
        (
            &mono,
            0,
            8,
            Monochrome,
            (16, 16),
            None,
            &[
                (point(Y, 0, 0), 32),
                (point(Y, 3, 5), 224),
                (point(Y, 15, 15), 224),
            ][..],
        ),
        (
            &yuv420,
            1,
            10,
            Yuv420,
            (64, 64),
            Some((32, 32)),
            &[
                (point(Y, 63, 63), 503),
                (point(U, 3, 5), 611),
                (point(U, 31, 31), 585),
                (point(V, 31, 31), 303),
            ][..],
        ),
        (
            &yuv422,
            1,
            10,
            Yuv422,
            (134, 69),
            Some((67, 69)),
            &[
                (point(Y, 133, 68), 299),
                (point(U, 3, 5), 264),
                (point(U, 66, 68), 493),
                (point(V, 66, 68), 554),
            ][..],
        ),
        (
            &yuv444,
            0,
            10,
            Yuv444,
            (67, 67),
            Some((67, 67)),
            &[
                (point(Y, 66, 66), 326),
                (point(U, 3, 5), 545),
                (point(U, 66, 66), 543),
                (point(V, 66, 66), 484),
            ][..],
        ),
    ];
    let mut viewer = Viewer::open()?;
    for (target, ordinal, depth, chroma, (width, height), uv, samples) in cases {
        let (header, _) = viewer
            .picture(
                target,
                ordinal,
                PictureSurface::Y,
                GrainPolicy::Skip,
                PictureView::Fit,
                BIG,
            )?
            .map_err(|code| format!("no {chroma:?} luma surface: {code:?}"))?;
        let info = header.document_info.ok_or("missing plane geometry")?;
        assert_eq!((info.bit_depth, info.chroma), (depth, chroma));
        assert_eq!(info.y, rect(0, 0, width, height));
        assert_eq!(info.u, uv.map(|(w, h)| rect(0, 0, w, h)));
        assert_eq!(info.v, info.u);
        for &(point, expected) in samples {
            assert_eq!(
                viewer.sample(target, ordinal, GrainPolicy::Skip, point)?,
                Ok(expected),
                "{chroma:?} {point:?}"
            );
        }
    }
    assert_eq!(
        viewer.sample(&mono, 0, GrainPolicy::Skip, point(U, 0, 0))?,
        Err(PictureFailure::Unsupported)
    );
    assert_eq!(
        viewer.sample(&yuv420, 1, GrainPolicy::Skip, point(V, 32, 31))?,
        Err(PictureFailure::OutOfRange)
    );
    assert_eq!(
        viewer.sample(&yuv422, 1, GrainPolicy::Skip, point(U, 66, 69))?,
        Err(PictureFailure::OutOfRange)
    );
    viewer.worker.finish()
}

/// The RGB view is the oracle for the color, the single planes for the codes.
#[test]
fn a_luma_sample_gives_the_whole_displayed_pixel() -> TestResult {
    use SamplePlane::{U, V, Y};
    let dir = tempfile::tempdir()?;
    let mono = fixture(
        dir.path(),
        1,
        "mono.ivf",
        include_bytes!("fixtures/syn-luma-palette2-row-mono-16x16-q0.ivf"),
    )?;
    let yuv420 = IVF_10.write(dir.path(), 2)?;
    let yuv422 = fixture(dir.path(), 3, "422.ivf", ODD_422)?;
    let mut viewer = Viewer::open()?;
    for (target, ordinal, chroma, points) in [
        (&mono, 0, None, [(0, 0), (3, 5), (15, 15)]),
        (&yuv420, 1, Some((2, 2)), [(0, 0), (31, 6), (63, 63)]),
        (&yuv422, 1, Some((2, 1)), [(0, 0), (77, 41), (133, 68)]),
    ] {
        let grain = GrainPolicy::Skip;
        let (header, pixels) = viewer
            .picture(
                target,
                ordinal,
                PictureSurface::Rgb,
                grain,
                PictureView::Fit,
                BIG,
            )?
            .map_err(|code| format!("no RGB view: {code:?}"))?;
        assert_eq!(u32::from(header.width), header.frame_width);
        for (x, y) in points {
            let color = viewer
                .color(target, ordinal, grain, point(Y, x, y))?
                .map_err(|code| format!("no color: {code:?}"))?;
            let at = 3 * (y * header.frame_width + x) as usize;
            assert_eq!(
                color.rgb.as_ref().map(<[u8; 3]>::as_slice),
                pixels.get(at..at + 3),
                "({x}, {y})"
            );
            for plane in [U, V] {
                let code = match chroma {
                    Some((sx, sy)) => Some(
                        viewer
                            .sample(target, ordinal, grain, point(plane, x / sx, y / sy))?
                            .map_err(|code| format!("no {plane:?}: {code:?}"))?,
                    ),
                    None => None,
                };
                assert_eq!(color.code(plane), code, "{plane:?} ({x}, {y})");
            }
        }
    }
    let chroma = viewer
        .color(&yuv422, 1, GrainPolicy::Skip, point(U, 66, 68))?
        .map_err(|code| format!("no color: {code:?}"))?;
    assert_eq!(
        (chroma.codes, chroma.rgb),
        ([None, Some(493), Some(554)], None)
    );
    viewer.worker.finish()
}

#[test]
fn sequence_crop_and_integer_zoom_keep_plane_coordinates() -> TestResult {
    let dir = tempfile::tempdir()?;
    let crop = fixture(
        dir.path(),
        1,
        "crop.obu",
        include_bytes!("fixtures/syn-2seq-crop-intra-64x64.obu"),
    )?;
    let mut viewer = Viewer::open()?;
    for (ordinal, visible, origin) in [(0, 32, 0), (1, 30, 2)] {
        let (header, pixels) = viewer
            .picture(
                &crop,
                ordinal,
                PictureSurface::U,
                GrainPolicy::Skip,
                PictureView::Zoom {
                    x: 60,
                    y: 60,
                    factor: 2,
                },
                PictureBox {
                    width: 8,
                    height: 6,
                },
            )?
            .map_err(|code| format!("no cropped surface: {code:?}"))?;
        let info = header.document_info.ok_or("missing plane geometry")?;
        assert_eq!((info.coded_width, info.coded_height), (64, 64));
        assert_eq!(info.y, rect(origin, origin, visible * 2, visible * 2));
        assert_eq!(info.u, Some(rect(origin / 2, origin / 2, visible, visible)));
        assert_eq!(info.v, info.u);
        assert_eq!((header.width, header.height), (4, 3));
        assert_eq!(
            header.view,
            PictureView::Zoom {
                x: visible - 4,
                y: visible - 3,
                factor: 2
            }
        );
        assert_eq!(pixels, [128; 4 * 3 * 3]);
        assert_eq!(
            viewer.sample(
                &crop,
                ordinal,
                GrainPolicy::Skip,
                point(SamplePlane::U, visible - 1, visible - 1)
            )?,
            Ok(128)
        );
    }
    let yuv422 = fixture(dir.path(), 2, "edge.ivf", ODD_422)?;
    let expected: Vec<u8> = [86, 117, 112, 94, 121, 123]
        .into_iter()
        .flat_map(|gray| [gray; 3])
        .collect();
    for (view, size) in [
        (
            PictureView::Native { x: 64, y: 67 },
            PictureBox {
                width: 3,
                height: 2,
            },
        ),
        (
            PictureView::Zoom {
                x: 64,
                y: 67,
                factor: 2,
            },
            PictureBox {
                width: 6,
                height: 4,
            },
        ),
    ] {
        let (header, pixels) = viewer
            .picture(&yuv422, 1, PictureSurface::U, GrainPolicy::Skip, view, size)?
            .map_err(|code| format!("no edge surface: {code:?}"))?;
        assert_eq!((header.width, header.height, header.view), (3, 2, view));
        assert_eq!(pixels, expected);
        assert_eq!(
            viewer.sample(&yuv422, 1, GrainPolicy::Skip, point(SamplePlane::U, 66, 68))?,
            Ok(493)
        );
    }
    viewer.worker.finish()
}

#[test]
fn each_grain_policy_uses_its_own_samples_and_display_pixels() -> TestResult {
    let dir = tempfile::tempdir()?;
    let grain = fixture(
        dir.path(),
        1,
        "grain.ivf",
        include_bytes!("fixtures/syn-3frame-filmgrain-inter-64x64-10bit.ivf"),
    )?;
    let mut viewer = Viewer::open()?;
    let mut output = None;
    for (policy, value, gray) in [
        (GrainPolicy::Apply, 110, 27),
        (GrainPolicy::Skip, 120, 30),
        (GrainPolicy::Apply, 110, 27),
    ] {
        let (header, pixels) = viewer
            .picture(
                &grain,
                2,
                PictureSurface::Y,
                policy,
                PictureView::Native { x: 3, y: 5 },
                PictureBox {
                    width: 1,
                    height: 1,
                },
            )?
            .map_err(|code| format!("no grain surface: {code:?}"))?;
        assert!(
            header
                .document_info
                .ok_or("missing grain metadata")?
                .film_grain
        );
        assert_eq!(header.output, *output.get_or_insert(header.output));
        assert_eq!(pixels, [gray; 3]);
        assert_eq!(
            viewer.sample(&grain, 2, policy, point(SamplePlane::Y, 3, 5))?,
            Ok(value)
        );
    }
    viewer.worker.finish()
}

fn hdr_fixtures() -> Fallible<[(&'static str, Vec<u8>, u8); 2]> {
    let pq = include_bytes!("fixtures/syn-pq-420-10bit-64x64.ivf");
    let mut hlg = [
        &pq[..70],
        &[0x64, 8, 0x20, 0x21, 1, 0, 0, 0, 0, 0x80],
        &pq[71..],
    ]
    .concat();
    let size = u32::try_from(hlg.len() - 44)?;
    hlg[32..36].copy_from_slice(&size.to_le_bytes());
    Ok([("pq.ivf", pq.to_vec(), 16), ("hlg.ivf", hlg, 18)])
}

#[test]
fn pq_and_hlg_refuse_rgb_and_preserve_native_diagnostics() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut viewer = Viewer::open()?;
    for (name, bytes, transfer) in hdr_fixtures()? {
        let target = fixture(dir.path(), u64::from(transfer), name, &bytes)?;
        let box_size = PictureBox {
            width: 1,
            height: 1,
        };
        let view = PictureView::Native { x: 3, y: 5 };
        for (surface, plane, value, gray) in [
            (PictureSurface::Y, SamplePlane::Y, 433, 108),
            (PictureSurface::U, SamplePlane::U, 520, 130),
            (PictureSurface::V, SamplePlane::V, 620, 155),
            (PictureSurface::Y, SamplePlane::Y, 433, 108),
        ] {
            let (header, pixels) = viewer
                .picture(&target, 0, surface, GrainPolicy::Skip, view, box_size)?
                .map_err(|code| format!("no diagnostic surface: {code:?}"))?;
            let info = header.document_info.ok_or("missing color metadata")?;
            assert_eq!(
                info.color,
                Some(PictureColor {
                    primaries: 9,
                    transfer,
                    matrix: 9,
                    full_range: false
                })
            );
            assert_eq!(pixels, [gray; 3]);
            assert_eq!(
                viewer.sample(&target, 0, GrainPolicy::Skip, point(plane, 3, 5))?,
                Ok(value)
            );
            assert_eq!(
                viewer.picture(
                    &target,
                    0,
                    PictureSurface::Rgb,
                    GrainPolicy::Skip,
                    view,
                    box_size
                )?,
                Err(PictureFailure::Unsupported)
            );
        }
    }
    viewer.worker.finish()
}

#[test]
fn hdr_scopes_follow_the_displayed_layer_and_sequence() -> TestResult {
    use studio_domain::layers::{HdrField, LayerFact, LayerScope};
    let dir = tempfile::tempdir()?;
    let target = fixture(
        dir.path(),
        17,
        "transition.obu",
        include_bytes!("../inspect/fixtures/c19-hdr-metadata.obu"),
    )?;
    let mut viewer = Viewer::open()?;
    for (ordinal, declaration) in [(1, Some((38, 1000))), (3, Some((817, 900))), (7, None)] {
        let (header, _) = viewer
            .picture(
                &target,
                ordinal,
                PictureSurface::Y,
                GrainPolicy::Skip,
                PictureView::Fit,
                BIG,
            )?
            .map_err(|e| format!("{e:?}"))?;
        let output = header.output.ok_or("missing output")?;
        assert_eq!(output.embedded_layer, 1);
        let query = ScopeQuery {
            output,
            info: *header.document_info.ok_or("missing info")?,
            grain: GrainPolicy::Skip,
            plane: SamplePlane::Y,
            region: rect(38, 4, 4, 5),
        };
        let Event::PictureScope { page, .. } = viewer.scope(&target, query)? else {
            return Err("missing measurement".into());
        };
        let row = page
            .hdr
            .ok_or_else(|| format!("Missing metadata for {output:?}"))?;
        assert_eq!(row.origin, output.showing_offset);
        assert_eq!(
            row.scope,
            LayerScope::Extended {
                id: output.extended_layer
            }
        );
        let LayerFact::Hdr {
            content_light,
            mastering_display,
            embedded: 1,
            ..
        } = row.fact
        else {
            return Err("missing layer".into());
        };
        if let Some((offset, level)) = declaration {
            assert!(
                matches!(
                    content_light,
                    HdrField::Declared {
                        ref origin, value: [Some(cll), Some(400)], unresolved: None
                    } if cll == level && origin.offset == offset && origin.inherited_from == Some(0)
                ),
                "{content_light:?}"
            );
            assert!(
                matches!(mastering_display, HdrField::Declared { origin, .. } if origin.offset == 47)
            );
        } else {
            assert_eq!(content_light, HdrField::Absent);
            assert_eq!(mastering_display, HdrField::Absent);
        }
        if ordinal == 3 {
            assert_eq!(
                page.columns,
                [[815, 951], [798, 954], [797, 1004], [16, 801]]
            );
            assert_eq!(page.histogram[940], 1);
            assert_eq!(page.histogram[952], 2);
            assert_eq!(query.nominal(), Some(64..=940));
        }
    }
    viewer.worker.finish()
}

#[test]
fn native_scopes_verify_range_and_held_source_on_pq_and_hlg() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut viewer = Viewer::open()?;
    for (name, bytes, transfer) in hdr_fixtures()? {
        let target = fixture(dir.path(), u64::from(transfer), name, &bytes)?;
        let (header, _) = viewer
            .picture(
                &target,
                0,
                PictureSurface::Y,
                GrainPolicy::Skip,
                PictureView::Fit,
                PictureBox {
                    width: 8,
                    height: 8,
                },
            )?
            .map_err(|code| format!("{code:?}"))?;
        let info = *header.document_info.ok_or("missing geometry")?;
        assert_eq!(info.color.ok_or("missing color")?.transfer, transfer);
        let query = ScopeQuery {
            output: header.output.ok_or("missing output")?,
            info,
            grain: GrainPolicy::Skip,
            plane: SamplePlane::Y,
            region: rect(3, 5, 1, 1),
        };
        let Event::PictureScope {
            page,
            query: actual,
            first,
            ..
        } = viewer.scope(&target, query)?
        else {
            return Err("missing scope".into());
        };
        assert_eq!((*actual, first), (query, 0));
        assert_eq!(page.histogram.len(), 1024);
        assert_eq!(page.histogram[433], 1);
        assert_eq!(page.histogram.iter().sum::<u32>(), 1);
        assert_eq!(page.columns, [[433, 433]]);
        let mut wrong = query;
        wrong.info.color.as_mut().ok_or("missing color")?.full_range = true;
        for invalid in [
            wrong,
            ScopeQuery {
                region: rect(0, 0, 0, 1),
                ..query
            },
        ] {
            assert!(matches!(
                viewer.scope(&target, invalid)?,
                Event::PictureUnavailable {
                    code: PictureFailure::InvalidRequest,
                    ..
                }
            ));
        }
        let mut changed = bytes;
        changed[70] ^= 1;
        let path = dir.path().join(name);
        if cfg!(windows) {
            // The verified handle prevents writes until the worker releases it.
            assert_eq!(
                fs::write(&path, &changed)
                    .err()
                    .and_then(|e| e.raw_os_error()),
                Some(32)
            );
            assert!(
                matches!(viewer.scope(&target, query)?, Event::PictureScope { page, .. } if page.columns == [[433, 433]])
            );
            viewer.worker.finish()?;
            viewer = Viewer::open()?;
        }
        fs::write(path, changed)?;
        assert!(matches!(
            viewer.scope(&target, query)?,
            Event::PictureUnavailable {
                code: PictureFailure::SourceChanged,
                ..
            }
        ));
    }
    viewer.worker.finish()
}

#[test]
fn canvas_chroma_follows_the_verified_input_at_both_depths() -> TestResult {
    for (bytes, layout, layer, depth) in [
        (
            include_bytes!("../inspect/fixtures/syn-atlas-multistream-side-by-side-8bit.obu")
                .as_slice(),
            1876,
            7,
            8,
        ),
        (
            include_bytes!("../inspect/fixtures/syn-atlas-multistream-side-by-side-10bit.obu")
                .as_slice(),
            5262,
            9,
            10,
        ),
    ] {
        let dir = tempfile::tempdir()?;
        let target = fixture(dir.path(), 1, "atlas.obu", bytes)?;
        let mut viewer = Viewer::open()?;
        let key = CanvasKey {
            layout,
            offset: layout,
            id: 5,
        };
        let size = PictureBox::clamped(256, 128);
        let point = SamplePoint {
            plane: SamplePlane::V,
            x: 71,
            y: 31,
        };
        let ask = canvas_sample(&target, key, point);
        check_canvas(&mut viewer, &target, key, size, depth)?;
        let (sample, _) = viewer.ask(ask)?;
        let Event::CanvasSample {
            color,
            inputs: CanvasInputs::Single { source },
            ..
        } = sample
        else {
            return Err(format!("{sample:?}").into());
        };
        assert_eq!(source.layers.extended, layer);
        assert_eq!(
            source.point,
            SamplePoint {
                x: 35,
                y: 27,
                ..point
            }
        );
        let (picture, _) = viewer
            .picture(
                &target,
                source.output,
                PictureSurface::V,
                GrainPolicy::Skip,
                PictureView::Fit,
                size,
            )?
            .map_err(|e| format!("{e:?}"))?;
        let event = picture.output.ok_or("Missing contributor output")?;
        assert_eq!(event.extended_layer, layer);
        assert_eq!(event.coded_offset, Some(source.coded));
        assert_eq!(event.showing_offset, Some(source.display));
        assert_eq!(
            viewer.sample(&target, source.output, GrainPolicy::Skip, source.point)?,
            Ok(color.code(point.plane).ok_or("missing code")?)
        );
        let path = dir.path().join("atlas.obu");
        if cfg!(windows) {
            assert_eq!(
                fs::write(&path, b"changed")
                    .err()
                    .and_then(|e| e.raw_os_error()),
                Some(32)
            );
            assert!(matches!(
                viewer.ask(canvas_sample(&target, key, point))?.0,
                Event::CanvasSample { .. }
            ));
            drop(viewer);
            fs::write(&path, b"changed")?;
        } else {
            fs::write(&path, b"changed")?;
            assert!(matches!(
                viewer.ask(canvas_sample(&target, key, point))?.0,
                Event::PictureUnavailable {
                    code: PictureFailure::SourceChanged,
                    ..
                }
            ));
        }
    }
    Ok(())
}

#[test]
fn blend_inputs_refer_to_native_planes_in_the_same_document() -> TestResult {
    for (bytes, layout, depth, blend, tex, alpha, bg) in [
        (
            include_bytes!("../inspect/fixtures/syn-atlas-alpha-paired-8bit.obu").as_slice(),
            37,
            8,
            202,
            212,
            227,
            128,
        ),
        (
            include_bytes!("../inspect/fixtures/syn-atlas-alpha-paired-10bit.obu").as_slice(),
            38,
            10,
            789,
            823,
            912,
            512,
        ),
    ] {
        let dir = tempfile::tempdir()?;
        let target = fixture(dir.path(), 1, "alpha.obu", bytes)?;
        let other = fixture(dir.path(), 2, "other.obu", bytes)?;
        let mut viewer = Viewer::open()?;
        let key = CanvasKey {
            layout,
            offset: layout,
            id: 5,
        };
        let size = PictureBox::clamped(256, 128);
        check_canvas(&mut viewer, &target, key, size, depth)?;
        let point = SamplePoint {
            plane: SamplePlane::V,
            x: 41,
            y: 19,
        };
        assert!(matches!(
            viewer.ask(canvas_sample(&other, key, point))?.0,
            Event::PictureUnavailable { .. }
        ));
        let (sample, _) = viewer.ask(canvas_sample(&target, key, point))?;
        let Event::CanvasSample {
            color,
            inputs:
                CanvasInputs::Blend {
                    texture,
                    texture_value,
                    mask,
                    mask_value,
                    background,
                },
            ..
        } = sample
        else {
            return Err(format!("{sample:?}").into());
        };
        assert_eq!(
            (
                color.code(point.plane),
                texture_value,
                mask_value,
                background
            ),
            (Some(blend), tex, alpha, bg)
        );
        let y_point = |x, y| SamplePoint {
            plane: SamplePlane::Y,
            x,
            y,
        };
        assert_eq!(mask.point, y_point(62, 40));
        assert_eq!(
            texture.point,
            SamplePoint {
                x: 28,
                y: 18,
                ..point
            }
        );
        for (input, expected) in [(mask, alpha), (texture, tex)] {
            assert_eq!(
                viewer.sample(&target, input.output, GrainPolicy::Skip, input.point)?,
                Ok(expected)
            );
        }
        let (x, y) = if depth == 8 { (26, 33) } else { (45, 55) };
        let zero = viewer.ask(canvas_sample(&target, key, y_point(x, y)))?.0;
        assert!(
            matches!(zero,Event::CanvasSample{color,inputs:CanvasInputs::Blend{mask_value:0,background,..},..} if color.code(SamplePlane::Y) == Some(background))
        );
        let full = viewer.ask(canvas_sample(&target, key, y_point(12, 2)))?.0;
        let expected = if depth == 8 { 83 } else { 404 };
        assert!(
            matches!(full,Event::CanvasSample{color,inputs:CanvasInputs::Single {source},..} if color.code(SamplePlane::Y) == Some(expected) && source.point == y_point(0,0))
        );
        viewer.worker.finish()?;
    }
    Ok(())
}

fn canvas_sample(
    target: &PictureTarget,
    key: CanvasKey,
    point: SamplePoint,
) -> impl FnOnce(u64) -> Command + '_ {
    move |generation| Command::CanvasSample {
        generation,
        target: target.clone(),
        key,
        point,
    }
}

fn check_canvas(
    viewer: &mut Viewer,
    target: &PictureTarget,
    key: CanvasKey,
    size: PictureBox,
    depth: u8,
) -> TestResult {
    let point = SamplePoint {
        plane: SamplePlane::V,
        x: 71,
        y: 31,
    };
    let display = |generation| Command::Picture {
        generation,
        target: target.clone(),
        frame: PictureFrame::Canvas { key },
        view: PictureView::Fit,
        options: PictureOptions {
            surface: PictureSurface::V,
            grain: GrainPolicy::Skip,
        },
        size,
    };
    let (event, pixels) = viewer.ask(display)?;
    let Event::Picture { picture } = event else {
        return Err(format!("{event:?}").into());
    };
    assert_eq!(picture.origin, PictureOrigin::Canvas(key));
    assert_eq!((picture.frame_width, picture.frame_height), (72, 32));
    assert!(picture.output.is_none() && picture.frame_count.is_none());
    assert_eq!(
        picture
            .document_info
            .ok_or("Missing canvas geometry")?
            .bit_depth,
        depth
    );
    assert_eq!(pixels.ok_or("Missing canvas pixels")?.len(), 72 * 32 * 3);
    assert!(matches!(
        viewer
            .ask(canvas_sample(target, CanvasKey { id: 4, ..key }, point))?
            .0,
        Event::PictureUnavailable { .. }
    ));
    assert!(matches!(
        viewer
            .ask(canvas_sample(target, key, SamplePoint { x: 72, ..point }))?
            .0,
        Event::PictureUnavailable {
            code: PictureFailure::OutOfRange,
            ..
        }
    ));
    assert!(matches!(
        viewer
            .ask(canvas_sample(
                target,
                key,
                SamplePoint {
                    x: 0,
                    y: 0,
                    ..point
                }
            ))?
            .0,
        Event::CanvasSample {
            inputs: CanvasInputs::Background,
            ..
        }
    ));

    Ok(())
}

#[test]
fn canvas_pair_requires_two_current_documents_in_one_native_domain() -> TestResult {
    use studio_domain::compare::canvas::CanvasRequest;
    use studio_domain::job::WirePath;
    let dir = tempfile::tempdir()?;
    let eight = include_bytes!("../inspect/fixtures/syn-atlas-alpha-paired-8bit.obu");
    let ten = include_bytes!("../inspect/fixtures/syn-atlas-alpha-paired-10bit.obu");
    let request = |name: &str, bytes: &[u8], id, offset| -> Fallible<CanvasRequest> {
        let target = fixture(dir.path(), id, name, bytes)?;
        let file =
            crate::common::key(&dir.path().join(name)).ok_or("Cannot resolve the canvas file.")?;
        Ok(CanvasRequest {
            target,
            file,
            key: CanvasKey {
                id: 5,
                layout: offset,
                offset,
            },
        })
    };
    let a = request("a.obu", eight, 1, 37)?;
    let b = request("b.obu", eight, 2, 1877)?;
    let other = request("other.obu", ten, 3, 38)?;
    let missing = request("missing.obu", &eight[..620], 4, 37)?;
    let mut viewer = Viewer::open()?;
    let mut compare = |right: &CanvasRequest| -> Fallible<Event> {
        let (event, pixels) = viewer.ask(|generation| Command::CompareCanvases {
            generation,
            sides: Box::new([a.clone(), right.clone()]),
            point: SamplePoint {
                plane: SamplePlane::V,
                x: 41,
                y: 19,
            },
        })?;
        assert!(pixels.is_none());
        Ok(event)
    };
    let readings = match compare(&b)? {
        Event::ComparedCanvases { readings, .. } => readings,
        Event::PictureUnavailable { code, side, .. } => {
            return Err(format!("Canvas comparison failed with {code:?} on {side:?}.").into());
        }
        _ => return Err("Expected two canvases.".into()),
    };
    assert_eq!(readings.each_ref().map(|r| r.value), [202, 72]);
    for (i, (sequence, config)) in [([59, 621], 12), ([1899, 2576], 1852)]
        .into_iter()
        .enumerate()
    {
        let layers = &readings[i].layers;
        assert_eq!(layers.len(), 2);
        for (layer, byte) in layers.iter().zip(sequence) {
            assert_eq!(layer.sequence, byte);
            assert_eq!(layer.configuration, Some(config));
        }
    }
    let mut stale = b.clone();
    stale.key.layout = 37;
    for failed in [&other, &missing, &stale] {
        assert!(matches!(compare(failed)?, Event::PictureUnavailable { .. }));
    }
    for (name, expected) in [("other.obu", Some(other.file.clone())), ("gone.obu", None)] {
        let mut moved = b.clone();
        *moved.target.path_mut() = WirePath::from_path(&dir.path().join(name));
        assert!(matches!(compare(&moved)?, Event::PictureUnavailable {
                code: PictureFailure::SourceChanged,
                file,
                side: Some(studio_domain::compare::Side::B),
                ..
            } if file == expected));
    }
    fs::write(dir.path().join("b.obu"), ten)?;
    assert!(matches!(
        compare(&b)?,
        Event::PictureUnavailable {
            code: PictureFailure::SourceChanged,
            file: Some(file),
            side: Some(studio_domain::compare::Side::B),
            ..
        } if file == b.file
    ));
    Ok(())
}
