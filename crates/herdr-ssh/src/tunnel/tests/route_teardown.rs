//! FT-8: a route's teardown (C2.5). `Complete` comes only after every leg's
//! session task has ended, from the destination outwards, within one
//! deadline for the whole route. Each check runs once as written and once
//! with its mutant, which must fail it for its own reason. The shared
//! signing tracker's check is in `signing.rs`, which serialises the tests
//! that hold a signature.

use super::*;
use crate::{
    Leg, Route,
    hooks::Event,
    test_host::{Behavior, TestHost},
};

fn route_through(jumps: &[TestHost]) -> Result<Route, Violation> {
    let legs = jumps
        .iter()
        .map(|jump| Leg::pinned(target(jump.port), &jump.pins))
        .collect::<Result<Vec<_>>>()
        .map_err(fixture)?;
    Route::through(legs).map_err(fixture)
}

/// FT-8 and mutant (a): the receipt follows the join of every leg's session
/// task, the destination's first and leg 0's last.
fn ft8_check(mutant: Option<Mutant>) -> Result<(), Violation> {
    let jumps = [
        TestHost::start(Behavior::Silent),
        TestHost::start(Behavior::Silent),
    ];
    let host = TestHost::start(Behavior::Flood);
    let mut run = start_watched_via(
        &route_through(&jumps)?,
        &target(host.port),
        &host.pins,
        watched_key(80, None),
        "flood",
        Deadlines::default(),
        removing(mutant),
    );
    // Output is flowing, so every leg is up.
    let mut first = [0; 1];
    run.stream.read_exact(&mut first).map_err(fixture)?;
    run.tunnel.stop();
    let _ = receipt(&run.tunnel)?;
    released_at_receipt(&run.probe)?;
    let order: Vec<usize> = run
        .probe
        .events()
        .into_iter()
        .filter_map(|event| match event {
            Event::LegEnded(leg) => Some(leg),
            _ => None,
        })
        .collect();
    if order != [2, 1, 0] {
        return Err(Violation::LegsOutOfOrder);
    }
    for jump in &jumps {
        if !TestHost::wait_for(&jump.seen.ended, 1, SETTLE) {
            return Err(fixture("a jump never saw its session end"));
        }
    }
    Ok(())
}

#[test]
fn ft8_receipt_follows_every_leg_from_the_destination_out() {
    holds(ft8_check(None));
}

#[test]
fn ft8_skipping_a_jump_join_is_caught() {
    assert_eq!(
        ft8_check(Some(Mutant::SkipJumpJoin)),
        Err(Violation::HandlerHeld)
    );
}

/// FT-8 mutant (c): with every leg's join 1.5 s late, three jumps and the
/// destination need about 10 s, so the route's one 5 s deadline settles
/// `Unproven` at about 5 s; a deadline per leg would wait them all out.
fn ft8_deadline_check(mutant: Option<Mutant>) -> Result<(), Violation> {
    let jumps = [
        TestHost::start(Behavior::Silent),
        TestHost::start(Behavior::Silent),
        TestHost::start(Behavior::Silent),
    ];
    let host = TestHost::start(Behavior::Silent);
    let hooks = Hooks {
        join_delay: Some(Duration::from_millis(1500)),
        ..removing(mutant)
    };
    let run = start_watched_via(
        &route_through(&jumps)?,
        &target(host.port),
        &host.pins,
        watched_key(81, None),
        "silent",
        Deadlines::default(),
        hooks,
    );
    if !TestHost::wait_for(&host.seen.execs, 1, SETTLE) {
        return Err(fixture("the command never reached the destination"));
    }
    let stopped = Instant::now();
    run.tunnel.stop();
    let outcome = unproven(&run.tunnel);
    let elapsed = stopped.elapsed();
    outcome?;
    if elapsed > Duration::from_secs(7) {
        return Err(fixture(format!("settled {elapsed:?} after the stop")));
    }
    Ok(())
}

#[test]
fn ft8_the_route_shares_one_teardown_deadline() {
    holds(ft8_deadline_check(None));
}

#[test]
fn ft8_a_deadline_per_leg_is_caught() {
    assert_eq!(
        ft8_deadline_check(Some(Mutant::DeadlinePerLeg)),
        Err(Violation::CompleteInsteadOfUnproven)
    );
}
