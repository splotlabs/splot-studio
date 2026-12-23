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
    for (tag, mode_a, mode_b, rate, distortion, total, lambda, bits, prune, unchanged) in [
        (
            "420",
            404,
            423,
            55_866,
            41_274,
            1_877_859_697_079,
            72_247_607,
            23_808,
            (847, 888),
            (298, 312),
        ),
        (
            "420p10",
            39,
            40,
            536,
            19_839,
            3_959_819_642_614,
            1_155_961_710,
            7240,
            (236, 195),
            (35, 36),
        ),
    ] {
        let dir = tempfile::tempdir()?;
        let pair = captures(dir.path(), tag)?;
        let mut inspect = Inspect::spawn()?;
        assert!(matches!(
            attach(&mut inspect, &pair)?,
            Event::TracePaired { .. }
        ));
        let page = matches(&mut inspect, query(pair.id, Side::A, mode_a, 1))?;
        let hit = page.matches[0];
        assert_eq!((page.total, hit.row.index), (3, mode_b));
        assert!(
            matches!(hit.row.event,TraceEvent::Mode(m) if m.stage==TraceStage::Deadzone && m.planes==[true,false,false]
            && matches!(m.candidate.prediction,TracePrediction::Intra(intra) if intra.y_mode == TraceIntraMode::D67))
        );
        assert_eq!(page.psy_rd, [Some(0); 2]);
        let winners = if tag == "420" {
            [Some(882), Some(923)]
        } else {
            [Some(1548), Some(1229)]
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
        let back = matches(&mut inspect, query(pair.id, Side::B, mode_b, 0))?;
        assert_eq!(back.matches[0].row, page.selected);
        assert_eq!(
            back.matches[0].difference.costs,
            Costs::Comparable {
                rate: Increase(rate),
                distortion: Decrease(distortion),
                total: Decrease(total)
            }
        );
        let same = matches(&mut inspect, query(pair.id, Side::A, unchanged.0, 1))?;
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
