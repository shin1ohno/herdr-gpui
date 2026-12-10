//! F1 review N2: a route with a leg whose pins are all of key types this
//! client cannot verify is refused before anything is connected, so no jump
//! in front of that leg learns a user name or a signature for a connection
//! that cannot succeed. The lowest such leg is the one reported.

use super::*;
use crate::{
    Leg, Route,
    test_host::{Behavior, Seen, TestHost},
};

/// Pins of a type outside the client's allow-list.
fn unverifiable() -> Pins {
    let mut blob = Vec::new();
    crate::host_key::write_string(&mut blob, b"ssh-dss");
    Pins::Keys(vec![HostKey::from_blob(blob).unwrap()])
}

#[test]
fn a_destination_no_pin_can_verify_is_refused_before_the_first_jump() {
    let jump = TestHost::start(Behavior::Silent);
    let route = Route::through(vec![Leg::pinned(target(jump.port), &jump.pins).unwrap()]).unwrap();
    let (mut stream, tunnel) = start_via(
        &route,
        &target(closed_port()),
        &software_key(53),
        &unverifiable(),
        "never",
        Deadlines::default(),
        Hooks::default(),
    )
    .unwrap();
    stream.set_read_timeout(Some(SETTLE)).unwrap();
    assert_eq!(stream.read_to_end(&mut Vec::new()).unwrap(), 0);
    assert_eq!(
        tunnel.wait_exit(Duration::ZERO),
        Some(TunnelExit::Ssh(Failure::HostKeyChanged))
    );
    assert_eq!(Seen::get(&jump.seen.connections), 0);
}

#[test]
fn a_jump_no_pin_can_verify_is_refused_before_the_first_jump() {
    let first = TestHost::start(Behavior::Silent);
    let route = Route::through(vec![
        Leg::pinned(target(first.port), &first.pins).unwrap(),
        Leg::pinned(target(closed_port()), &unverifiable()).unwrap(),
    ])
    .unwrap();
    let refused = |leg: usize, failure: JumpFailure| {
        leg == 1 && failure == JumpFailure::Session(Failure::HostKeyChanged)
    };
    let (mut stream, tunnel) = start_via(
        &route,
        &target(closed_port()),
        &software_key(54),
        &pins(),
        "never",
        Deadlines::default(),
        Hooks::default(),
    )
    .unwrap();
    stream.set_read_timeout(Some(SETTLE)).unwrap();
    assert_eq!(stream.read_to_end(&mut Vec::new()).unwrap(), 0);
    assert!(matches!(
        tunnel.wait_exit(Duration::ZERO),
        Some(TunnelExit::Jump { leg, failure }) if refused(leg, failure)
    ));
    let stop = AtomicBool::new(false);
    assert!(matches!(
        scan_via(&route, &target(closed_port()), &Pins::None, &software_key(54), &stop),
        Err(crate::Error::Jump { leg, failure }) if refused(leg, failure)
    ));
    assert_eq!(Seen::get(&first.seen.connections), 0);
}
