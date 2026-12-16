//! Hybrid logical clocks: a remote stamp too far ahead is refused, the
//! counter never repeats a stamp, and a wall clock that jumps backwards
//! never makes a stamp go backwards.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::sync::Arc;
use std::time::Duration;

use proptest::prelude::*;
use rustnative_core::{Clock, ManualClock};
use rustnative_sync::{Hlc, HlcClock};

const EPOCH: Duration = Duration::from_secs(1_700_000_000);

fn clock(replica: u64) -> (HlcClock, ManualClock) {
    let manual = ManualClock::new();
    (HlcClock::with_clock(replica, Arc::new(manual.clone()), EPOCH), manual)
}

// L9-F12
#[test]
fn a_stamp_beyond_the_drift_bound_does_not_move_the_clock() {
    let (clock, _) = clock(1);
    let poisoned = Hlc { wall: u64::MAX - 1, counter: 0, replica: 9 };
    assert!(clock.observe(poisoned).is_err(), "a forged far-future stamp is refused");
    let next = clock.now();
    assert!(next.wall < u64::MAX / 2, "local stamps still follow wall time: {next:?}");

    // Within the bound, a remote stamp is adopted.
    let ahead = Hlc { wall: next.wall + 1_000, counter: 4, replica: 9 };
    assert!(clock.observe(ahead).is_ok());
    assert!(clock.now() > ahead);
}

// L9-F12
#[test]
fn a_full_counter_moves_to_the_next_millisecond_instead_of_repeating() {
    let (clock, _) = clock(1);
    let now = clock.now();
    clock.observe(Hlc { wall: now.wall, counter: u32::MAX, replica: 9 }).unwrap();
    let (first, second) = (clock.now(), clock.now());
    assert!(first > Hlc { wall: now.wall, counter: u32::MAX, replica: 9 });
    assert!(second > first, "two local stamps are never equal: {first:?} {second:?}");
}

// Selected by `-- property` (the nightly 100 000-case run).
mod property {
    use super::*;

    proptest! {
        // Task 8.4: an injected wall clock that jumps forwards and backwards.
        #[test]
        fn stamps_only_go_forwards_whatever_the_wall_clock_does(
            steps in prop::collection::vec((any::<bool>(), 0u64..5_000, any::<bool>(), 0u64..120_000), 1..60)
        ) {
            let (clock, manual) = clock(1);
            let mut last = clock.now();
            for (back, jump, remote, ahead) in steps {
                let now = manual.now();
                let jump = Duration::from_millis(jump);
                manual.set(if back { now.saturating_sub(jump) } else { now + jump });
                if remote {
                    // Some within the bound, some beyond it.
                    let wall = last.wall + ahead;
                    #[expect(clippy::let_underscore_must_use, reason = "only that this does not panic is under test, not what it returns")]
                    let _ = clock.observe(Hlc { wall, counter: 0, replica: 2 });
                }
                let stamp = clock.now();
                prop_assert!(stamp > last, "{stamp:?} after {last:?}");
                let physical = u64::try_from((EPOCH + manual.now()).as_millis()).unwrap();
                // Measured from physical time, not from the last stamp: a clock
                // that bounded drift from its own last stamp would creep ahead.
                prop_assert!(
                    stamp.wall <= (physical + 60_000).max(last.wall + 1),
                    "bounded drift: {stamp:?}, physical {physical}, after {last:?}"
                );
                last = stamp;
            }
        }
    }
}
