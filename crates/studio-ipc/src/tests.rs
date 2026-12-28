// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use std::io::{ErrorKind, PipeReader, PipeWriter, pipe};
use std::time::Instant;

use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn ends() -> io::Result<(Sender<PipeWriter>, Receiver<PipeReader>)> {
    let (bell, bells) = pipe()?;
    let memory = Memory::create()?;
    let sender = Sender::open_name(&memory.name, bells)?;
    Ok((sender, memory.receiver(bell)))
}

/// Bytes that show a wrong position, also one that is wrong by the size of
/// the ring.
fn pattern(len: usize) -> Vec<u8> {
    (0..len)
        .map(|at| at.wrapping_mul(2_654_435_761).to_le_bytes()[2])
        .collect()
}

#[test]
fn a_stream_longer_than_the_ring_arrives_whole() -> TestResult {
    let (mut sender, mut receiver) = ends()?;
    let sent = pattern(2 * CAPACITY + 12_345);
    let expected = sent.clone();
    let writer = thread::spawn(move || -> io::Result<()> {
        // Short and long writes, so that some cross the end of the ring.
        let mut rest = sent.as_slice();
        for len in [1, 4, 300, PIECE - 1, PIECE + 1, 5 * PIECE, 64 * 1024]
            .into_iter()
            .cycle()
        {
            let (now, later) = rest.split_at(len.min(rest.len()));
            sender.write_all(now)?;
            sender.flush()?;
            rest = later;
            if rest.is_empty() {
                return Ok(());
            }
        }
        Ok(())
    });
    let mut got = Vec::new();
    receiver.read_to_end(&mut got)?;
    assert!(writer.join().is_ok_and(|written| written.is_ok()));
    assert!(got == expected, "{} of {}", got.len(), expected.len());
    Ok(())
}

#[test]
fn a_message_waits_for_its_reader_after_the_writer_ended() -> TestResult {
    let (mut sender, mut receiver) = ends()?;
    sender.write_all(b"first ")?;
    sender.flush()?;
    sender.write_all(b"last")?;
    sender.flush()?;
    drop(sender);
    let mut got = String::new();
    receiver.read_to_string(&mut got)?;
    assert_eq!(got, "first last");
    assert_eq!(receiver.read(&mut [0; 8])?, 0);
    Ok(())
}

/// The app can be killed while the ring is full. The engine must not stay.
#[test]
fn a_writer_on_a_full_ring_stops_when_the_reader_ends() -> TestResult {
    let (mut sender, receiver) = ends()?;
    let writer = thread::spawn(move || sender.write_all(&pattern(CAPACITY + 1)));
    let started = Instant::now();
    while receiver.memory.map.written().load(Ordering::Acquire) < CAPACITY as u64 {
        assert!(started.elapsed() < Duration::from_secs(30));
        thread::sleep(FULL_PAUSE);
    }
    assert!(!writer.is_finished());
    drop(receiver);
    let written = writer.join();
    assert!(
        matches!(&written, Ok(Err(error)) if error.kind() == ErrorKind::BrokenPipe),
        "{written:?}"
    );
    Ok(())
}

#[test]
fn damaged_counters_and_other_output_are_refused() -> TestResult {
    let refused = |got: io::Result<usize>| matches!(got, Err(error) if error.kind() == ErrorKind::InvalidData);
    let (sender, mut receiver) = ends()?;
    for written in [CAPACITY as u64 + 1, u64::MAX] {
        sender.map.written().store(written, Ordering::Release);
        assert!(refused(receiver.read(&mut [0; 8])), "{written}");
    }
    let (mut sender, receiver) = ends()?;
    receiver.memory.map.read().store(1, Ordering::Release);
    assert!(refused(sender.write(&[0; 8])));
    // An engine that does not use the memory.
    let mut receiver = Memory::create()?.receiver(b"{\"protocol\"".as_slice());
    assert!(refused(receiver.read(&mut [0; 8])));
    Ok(())
}

#[test]
fn the_mapping_refuses_a_position_outside_the_ring() -> TestResult {
    let (mut map, name) = Map::create()?;
    map::forget(&name);
    for at in [CAPACITY - 7, CAPACITY, usize::MAX] {
        assert!(map.put(at, &[0; 8]).is_err(), "{at}");
        assert!(map.get(at, &mut [0; 8]).is_err(), "{at}");
    }
    assert!(map.put(CAPACITY - 8, &[1; 8]).is_ok());
    let mut got = [0; 8];
    map.get(CAPACITY - 8, &mut got)?;
    assert_eq!(got, [1; 8]);
    Ok(())
}

/// The start of a message that a killed writer left must not look like
/// a clean end.
#[test]
fn bytes_without_a_bell_arrive_before_the_end() -> TestResult {
    /// Writes while the reader waits, then ends.
    struct Killed(Option<Sender<Vec<u8>>>);

    impl Read for Killed {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            if let Some(mut sender) = self.0.take() {
                sender.write_all(b"cut")?;
            }
            Ok(0)
        }
    }

    let memory = Memory::create()?;
    let writer = Killed(Some(Sender::open_name(&memory.name, Vec::new())?));
    let mut got = String::new();
    memory.receiver(writer).read_to_string(&mut got)?;
    assert_eq!(got, "cut");
    Ok(())
}

/// A bell that fails neither repeats bytes nor loses the signal.
#[test]
fn a_bell_that_fails_once_changes_nothing() -> TestResult {
    /// The first `flush` fails.
    #[derive(Default)]
    struct Fails(bool, usize);

    impl Write for Fails {
        fn write(&mut self, bells: &[u8]) -> io::Result<usize> {
            self.1 += bells.len();
            Ok(bells.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            if std::mem::replace(&mut self.0, true) {
                return Ok(());
            }
            Err(io::ErrorKind::Interrupted.into())
        }
    }

    // `write_all` sends the bytes of a failed `write` again.
    let memory = Memory::create()?;
    let mut sender = Sender::open_name(&memory.name, Fails::default())?;
    sender.write_all(&vec![1; 3 * PIECE])?;
    assert_eq!(sender.written, 3 * PIECE as u64);

    let memory = Memory::create()?;
    let mut sender = Sender::open_name(&memory.name, Fails::default())?;
    sender.write_all(b"x")?;
    assert!(sender.flush().is_err());
    let before = sender.bell.1;
    sender.flush()?;
    assert_eq!(sender.bell.1, before + 1);
    Ok(())
}

/// An access after the end of the memory would stop the window.
#[cfg(unix)]
#[test]
fn the_child_cannot_make_the_memory_shorter() -> TestResult {
    let memory = Memory::create()?;
    let sender = Sender::open_name(&memory.name, Vec::new())?;
    assert!(sender.map.memory.set_len(0).is_err());
    Ok(())
}

/// Each case leaves no name, so no memory can stay after both processes.
/// Linux has no names.
#[cfg(not(target_os = "linux"))]
#[test]
fn the_name_is_gone_after_the_child_opened_it_or_never_did() -> TestResult {
    let memory = Memory::create()?;
    let name = memory.name.clone();
    assert!(Map::open(&name).is_ok());
    drop(memory);
    assert!(Map::open(&name).is_err());

    let memory = Memory::create()?;
    let name = memory.name.clone();
    let sender = Sender::open_name(&name, Vec::new())?;
    #[cfg(unix)]
    assert!(Map::open(&name).is_err());
    drop((memory, sender));
    assert!(Map::open(&name).is_err());
    Ok(())
}
