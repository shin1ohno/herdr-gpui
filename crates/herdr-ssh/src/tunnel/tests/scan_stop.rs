//! F1 review N1: a stop during a routed scan cuts and joins what the scan
//! started before `scan_via` returns, as a tunnel's teardown does: the
//! authenticated jumps' sessions from the last outwards, and a handshake in
//! flight, rather than aborting the scan's task and leaving them to run
//! unjoined. Each scenario runs once as written and once with the mutant
//! that aborts, which must fail it for its own reason.

use super::*;
use crate::{
    Leg, Route,
    hooks::{Event, Probe},
    test_host::{Behavior, StalledPeer, TestHost},
};

/// Where the scan is when the caller stops it.
#[derive(Debug, Clone, Copy)]
enum Stage {
    /// The second of two jumps holds its authentication reply; the first
    /// jump's session is authenticated.
    Authentication,
    /// The destination stalls in the key exchange behind one jump.
    KeyExchange,
}

fn through(jumps: &[&TestHost]) -> Result<Route, Violation> {
    let legs = jumps
        .iter()
        .map(|jump| Leg::pinned(target(jump.port), &jump.pins))
        .collect::<Result<Vec<_>>>()
        .map_err(fixture)?;
    Route::through(legs).map_err(fixture)
}

fn scan_stop_check(stage: Stage, mutant: Option<Mutant>) -> Result<(), Violation> {
    let first = TestHost::start(Behavior::Silent);
    let second = TestHost::holding_auth(Behavior::Silent);
    let stalled = StalledPeer::start(true);
    let (route, destination) = match stage {
        Stage::Authentication => (through(&[&first, &second])?, closed_port()),
        Stage::KeyExchange => (through(&[&first])?, stalled.port),
    };
    let probe = Arc::new(Probe::default());
    let mut hooks = removing(mutant);
    hooks.probe = Some(Arc::clone(&probe));
    let stop = Arc::new(AtomicBool::new(false));
    let scanning = {
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            scan_via_with(
                &route,
                &target(destination),
                &Pins::None,
                &software_key(52),
                &stop,
                Deadlines::default(),
                hooks,
            )
        })
    };
    let reached = match stage {
        Stage::Authentication => TestHost::wait_for(&second.seen.auths, 1, SETTLE),
        Stage::KeyExchange => {
            let accepted = TestHost::wait_for(&stalled.accepted, 1, SETTLE);
            // Long enough for the client to be waiting on the stalled peer.
            std::thread::sleep(Duration::from_millis(100));
            accepted
        }
    };
    stop.store(true, Ordering::Release);
    let scanned = scanning.join().map_err(|_| fixture("the scan panicked"))?;
    // What the scan had ended by the time it returned.
    let ended: Vec<usize> = probe
        .events()
        .into_iter()
        .filter_map(|event| match event {
            Event::LegEnded(leg) => Some(leg),
            _ => None,
        })
        .collect();
    // The stopped session no longer waits for this answer.
    second.answer_auth();
    if !reached {
        return Err(fixture(format!("the scan never reached {stage:?}")));
    }
    if !matches!(scanned, Err(crate::Error::Failure(Failure::Cancelled))) {
        return Err(fixture(format!("unexpected scan {scanned:?}")));
    }
    if ended != [1, 0] {
        return Err(Violation::LegsLeftRunning);
    }
    // The connections the legs owned were closed, not abandoned.
    let closed = match stage {
        Stage::Authentication => TestHost::wait_for(&second.seen.ended, 1, SETTLE),
        Stage::KeyExchange => TestHost::wait_for(&stalled.closed, 1, SETTLE),
    };
    if !closed || !TestHost::wait_for(&first.seen.ended, 1, SETTLE) {
        return Err(fixture("a leg's connection was never closed"));
    }
    Ok(())
}

#[test]
fn a_stop_during_a_jumps_authentication_ends_the_scans_legs() {
    holds(scan_stop_check(Stage::Authentication, None));
}

#[test]
fn a_stop_during_the_destinations_key_exchange_ends_the_scans_legs() {
    holds(scan_stop_check(Stage::KeyExchange, None));
}

/// Aborting the scan's task drops the sessions without joining them, so
/// `scan_via` returns before any leg has ended.
#[test]
fn aborting_a_stopped_scan_during_authentication_is_caught() {
    assert_eq!(
        scan_stop_check(Stage::Authentication, Some(Mutant::AbortScanOnStop)),
        Err(Violation::LegsLeftRunning)
    );
}

#[test]
fn aborting_a_stopped_scan_during_the_key_exchange_is_caught() {
    assert_eq!(
        scan_stop_check(Stage::KeyExchange, Some(Mutant::AbortScanOnStop)),
        Err(Violation::LegsLeftRunning)
    );
}
