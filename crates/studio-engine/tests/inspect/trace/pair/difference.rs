// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Expected indices and costs from the individual captures in the trace pair guide.

use super::*;
use studio_domain::trace::difference::{
    Change::{Decrease, Increase, Same},
    Costs, Status,
};
use studio_domain::trace::record::{TracePartitionOutcome, TraceStage};

#[test]
fn recorded_differences_keep_the_trial_order_and_cost_units() -> TestResult {
    for (tag, mode_a, mode_b, rank, rate, distortion, total, lambda, bits, prune, unchanged) in [
        (
            "420",
            59,
            60,
            2,
            70_400,
            50_962,
            2_177_634_133_842,
            72_247_607,
            23_024,
            (1033, 1125),
            (55, 56),
        ),
        (
            "420p10",
            39,
            36,
            1,
            926,
            13_433,
            3_849_507_636_618,
            1_155_961_710,
            7656,
            (1865, 1774),
            (35, 32),
        ),
    ] {
        let dir = tempfile::tempdir()?;
        let pair = captures(dir.path(), tag)?;
        let mut inspect = Inspect::spawn()?;
        assert!(matches!(
            attach(&mut inspect, &pair)?,
            Event::TracePaired { .. }
        ));
        let page = matches(&mut inspect, query(pair.id, Side::A, mode_a, rank))?;
        let hit = page.matches[0];
        assert_eq!((page.total, hit.row.index), (3, mode_b));
        assert!(
            matches!(hit.row.event,TraceEvent::Mode(m) if m.stage==TraceStage::Deadzone && m.planes==[true,false,false]
            && matches!(m.candidate.prediction,TracePrediction::Intra(intra) if intra.y_mode == TraceIntraMode::D67))
        );
        assert_eq!(page.psy_rd, [Some(0); 2]);
        let winners = if tag == "420" {
            [Some(1065), Some(1157)]
        } else {
            [Some(2268), Some(2067)]
        };
        assert_eq!(hit.leaves.map(|leaf| leaf.map(|r| r.index)), winners);
        for row in hit.leaves.into_iter().flatten() {
            assert_ne!(row.event.block(), hit.row.event.block());
        }
        let delta = hit.difference;
        assert_eq!(delta.choice_changed, Some(false));
        assert_eq!(delta.status, [Status::Selected, Status::Rejected]);
        assert_eq!(delta.qindex, Some(Increase(88)));
        assert_eq!(delta.lambda_q16, Some(Increase(lambda)));
        assert_eq!(
            delta.costs,
            Costs::Comparable {
                rate: Decrease(rate),
                distortion: Increase(distortion),
                total: Increase(total)
            }
        );
        let allocation = page.allocation.ok_or("Missing allocation.")?;
        assert_eq!(allocation.bits, Decrease(bits));
        assert_eq!(allocation.qindex, Increase(88));
        assert_eq!(allocation.buffer_room_bits, None);
        assert_eq!(allocation.recodes, Same);
        let back = matches(&mut inspect, query(pair.id, Side::B, mode_b, rank - 1))?;
        assert_eq!(back.matches[0].row, page.selected);
        assert_eq!(
            back.matches[0].difference.costs,
            Costs::Comparable {
                rate: Increase(rate),
                distortion: Decrease(distortion),
                total: Decrease(total)
            }
        );
        let same = matches(&mut inspect, query(pair.id, Side::A, unchanged.0, rank))?;
        assert_eq!(same.matches[0].row.index, unchanged.1);
        assert_eq!(same.matches[0].difference.choice_changed, Some(false));
        assert_eq!(same.matches[0].difference.status, [Status::Rejected; 2]);
        let page = matches(&mut inspect, query(pair.id, Side::A, prune.0, 2))?;
        let hit = page.matches[0];
        assert_eq!(hit.row.index, prune.1);
        assert_eq!(hit.difference.status, [Status::Pruned, Status::NotTried]);
        assert_eq!(hit.difference.choice_changed, Some(false));
        assert_eq!(hit.difference.costs, Costs::Unavailable);
        assert!(
            matches!(page.selected.event,TraceEvent::Partition(p) if p.outcome == TracePartitionOutcome::OverBound)
        );
        assert!(
            matches!(hit.row.event,TraceEvent::Partition(p) if p.outcome == TracePartitionOutcome::PrunedEarlyExit)
        );
    }
    Ok(())
}
