// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Playback of an opened document: read-ahead, rate and stops.

use super::*;

#[test]
fn document_playback_continues_at_its_rate_after_a_late_picture()
-> Result<(), Box<dyn std::error::Error>> {
    let interval = Duration::from_millis(200);
    let mut bytes = include_bytes!(
        "../../../tests/preview/fixtures/syn-3frame-filmgrain-inter-64x64-10bit.ivf"
    )
    .to_vec();
    // Five pictures per second.
    bytes[16..20].copy_from_slice(&5_u32.to_le_bytes());
    let dir = tempfile::tempdir()?;
    let target = document(dir.path(), &bytes)?;
    let shared = Shared::default();
    let mut shown = Vec::new();
    let result = play_native(&mut Previews::default(), &shared, &target, &mut |header| {
        shown.push((header.frame, Instant::now()));
        if header.frame == 0 {
            std::thread::sleep(interval * 2);
        }
    });
    assert!(result.is_ok(), "{result:?}");
    let frames: Vec<u64> = shown.iter().map(|(frame, _)| *frame).collect();
    assert_eq!(frames, [0, 1, 2]);
    let played = shown[2].1.duration_since(shown[0].1);
    assert!(played + MAX_PLAYBACK_DELAY >= interval * 3, "{played:?}");
    Ok(())
}

/// The decode thread waits on a full queue when the stop arrives.
#[test]
fn a_stop_ends_document_playback_that_decoded_ahead() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let target = long_document(dir.path())?;
    // The shown picture, the full queue and the one that waits.
    let decoded = READ_AHEAD_PICTURES as u64 + 2;
    assert_eq!(
        decoded_at_stop(&target, Duration::from_millis(500))?,
        Some(decoded)
    );
    Ok(())
}

/// A new session decodes again from the start of the document.
#[test]
fn a_stop_during_the_read_ahead_keeps_the_decoder_session() -> Result<(), Box<dyn std::error::Error>>
{
    let dir = tempfile::tempdir()?;
    let target = long_document(dir.path())?;
    for delay in 0..200 {
        let decoded = decoded_at_stop(&target, Duration::from_micros(delay * 20))?;
        assert!(decoded.is_some(), "{delay}");
    }
    Ok(())
}

/// Stops playback `delay` after its first picture, and gives the number of
/// pictures that the decoder session gave.
fn decoded_at_stop(
    target: &PictureTarget,
    delay: Duration,
) -> Result<Option<u64>, Box<dyn std::error::Error>> {
    let shared = Shared::default();
    let mut previews = Previews::default();
    let mut shown = 0;
    let result = play_native(&mut previews, &shared, target, &mut |_| {
        shown += 1;
        std::thread::sleep(delay);
        shared.submit(2, Request::Stop);
    });
    assert!(matches!(result, Err(Stopped::Superseded)), "{result:?}");
    assert_eq!(shown, 1);
    match previews.targets.last().map(|entry| &entry.target) {
        Some(Target::Result(result)) => Ok(result.decoded()),
        _ => Err("expected an open document".into()),
    }
}

/// Many copies of one key picture.
fn long_document(dir: &std::path::Path) -> Result<PictureTarget, Box<dyn std::error::Error>> {
    let key = include_bytes!(
        "../../../tests/preview/fixtures/syn-3frame-filmgrain-inter-64x64-10bit.ivf"
    );
    let unit = 12 + usize::try_from(u32::from_le_bytes(key[32..36].try_into()?))?;
    let mut bytes = key[..32].to_vec();
    for n in 0..READ_AHEAD_PICTURES as u64 * 4 {
        let start = bytes.len();
        bytes.extend_from_slice(&key[32..32 + unit]);
        bytes[start + 4..start + 12].copy_from_slice(&n.to_le_bytes());
    }
    document(dir, &bytes)
}

#[test]
fn the_read_ahead_counts_the_bytes_of_each_queued_picture() -> Result<(), mpsc::SendError<usize>> {
    let (taken, freed) = mpsc::channel();
    let mut queued = 0;
    assert!(wait_for_room(&mut queued, 1, &freed));
    // A larger picture waits until the small one is out.
    taken.send(1)?;
    assert!(wait_for_room(&mut queued, READ_AHEAD_BYTES * 2, &freed));
    assert_eq!(queued, READ_AHEAD_BYTES * 2);
    drop(taken);
    assert!(!wait_for_room(&mut queued, 1, &freed));
    Ok(())
}

fn play_native(
    previews: &mut Previews,
    shared: &Shared,
    target: &PictureTarget,
    shown: &mut dyn FnMut(PictureHeader),
) -> Outcome<()> {
    let context = Context {
        shared,
        serial: 0,
        request_id: 1,
        generation: 1,
        next_progress: Cell::default(),
    };
    let display = Display {
        planar: false,
        view: PictureView::Fit,
        size: PictureBox::clamped(64, 64),
        options: PictureOptions::default(),
    };
    previews.playback(&context, target, 0, display, &mut None, &mut |header, _| {
        shown(header);
    })
}
