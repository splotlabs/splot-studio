// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use std::io::{self, Cursor, Read, Write};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::time::Duration;

use studio_domain::analysis::AnalysisFailure;
use studio_domain::compare::{DescribeInput, ExternalReference, ReferenceFormat};
use studio_domain::job::WirePath;
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::GrainPolicy;
use studio_domain::protocol::{Command, Envelope, Event, read_event, write_message};

use super::{Shared, run_session};

const WAIT_LIMIT: Duration = Duration::from_secs(10);
const STREAM: &[u8] =
    include_bytes!("../../tests/preview/fixtures/syn-mlayer2-derived-sef-8bit.obu");
// The first read fills at most one 8 KiB BufReader buffer (each unit is smaller), so bytes remain.
const STREAM_COPIES: usize = 8 * 1024 / STREAM.len() + 1;

pub(super) struct ReferenceReadGate {
    read: SyncSender<()>,
}

impl ReferenceReadGate {
    pub(super) fn wait_for_eof<W: Write>(&self, shared: &Shared<W>, read: u64, total: u64) {
        if shared.stopped() {
            return;
        }
        assert!(
            read > 0 && read < total,
            "The reference read must be active."
        );
        assert!(
            self.read.send(()).is_ok(),
            "The input is waiting for the read."
        );
        let (_ledger, _) = shared
            .recorded
            .wait_timeout_while(shared.ledger(), WAIT_LIMIT, |_| !shared.stopped())
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(shared.stopped(), "The inspect input did not stop.");
    }
}

struct Input {
    command: Cursor<Vec<u8>>,
    read: Receiver<()>,
}

impl Read for Input {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let count = self.command.read(bytes)?;
        if count == 0 {
            self.read
                .recv_timeout(WAIT_LIMIT)
                .map_err(io::Error::other)?;
        }
        Ok(count)
    }
}

#[test]
fn inspect_eof_cancels_an_active_reference_read() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("reference.yuv");
    let layout = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/c01-reference-layout/layout-10bit.json"
    ))?;
    std::fs::write(
        &path,
        include_bytes!("../../../../tests/fixtures/c01-reference-layout/layout-10bit-le-a.yuv"),
    )?;
    let command = Command::CompareDescribe {
        input: DescribeInput::Reference {
            reference: ExternalReference {
                path: WirePath::from_path(&path),
                grain: GrainPolicy::Skip,
                format: ReferenceFormat::Raw(layout),
            },
        },
    };
    assert_eof_cancels_the_active_read(command)
}

/// The stream decode checks for a stop between its reads, a path apart from the reference reader.
#[test]
fn inspect_eof_cancels_an_active_stream_read() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("long.obu");
    // Each Annex B copy starts with its sequence header.
    std::fs::write(&path, STREAM.repeat(STREAM_COPIES))?;
    assert_eof_cancels_the_active_read(Command::CompareDescribe {
        input: DescribeInput::Stream {
            path: WirePath::from_path(&path),
            selection: LayerDecodeSelection::Default,
        },
    })
}

/// Holds the read at its first progress until the input ends, then expects a cancelled read.
fn assert_eof_cancels_the_active_read(command: Command) -> Result<(), Box<dyn std::error::Error>> {
    let mut pipe = Vec::new();
    write_message(&mut pipe, &Envelope::new(1, command))?;
    let (sent, received) = mpsc::sync_channel(1);
    let mut shared = Shared::new(Vec::new());
    shared.reference_read_gate = Some(ReferenceReadGate { read: sent });
    let mut input = Input {
        command: Cursor::new(pipe),
        read: received,
    };

    run_session(&mut input, &shared)?;

    let written = shared.out();
    let mut output = written.writer.as_slice();
    let (progress, pixels) = read_event(&mut output)?.ok_or("The read reported no progress.")?;
    assert_eq!(progress.request_id, 1);
    assert!(matches!(
        progress.body,
        Event::CompareProgress { read, total } if read > 0 && read < total
    ));
    assert!(pixels.is_none());
    let (answer, pixels) = read_event(&mut output)?.ok_or("The read returned no result.")?;
    assert_eq!(answer.request_id, 1);
    assert!(
        matches!(
            answer.body,
            Event::CompareFailed {
                code: AnalysisFailure::Cancelled,
                ..
            }
        ),
        "{:?}",
        answer.body
    );
    assert!(pixels.is_none());
    assert!(read_event(&mut output)?.is_none());
    Ok(())
}
