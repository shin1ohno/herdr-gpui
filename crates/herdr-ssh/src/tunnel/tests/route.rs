//! Routes through jump hosts against the in-process test host, which relays
//! `direct-tcpip` channels to 127.0.0.1 as sshd does (C2.2, C2.3). Each jump
//! and the destination is its own test host; the private-sshd tests
//! (`tests/sshd_route.rs`) cover OpenSSH itself.

use super::*;
use crate::{
    Forward, Leg, Route,
    forward::Error as ForwardError,
    test_host::{Behavior, Seen, TestHost},
};

fn leg(host: &TestHost) -> Leg {
    Leg::pinned(target(host.port), &host.pins).unwrap()
}

fn through(hosts: &[&TestHost]) -> Route {
    Route::through(hosts.iter().map(|host| leg(host)).collect()).unwrap()
}

fn exit_seven() -> Behavior {
    Behavior::Exit {
        stdout: b"routed\n".to_vec(),
        status: 7,
    }
}

/// Runs `command` through `route` to `host` and reads the stream to its end.
fn run_via(
    route: &Route,
    host: &TestHost,
    pins: &Pins,
    deadlines: Deadlines,
) -> (Vec<u8>, Watched) {
    run_via_with(route, host, pins, deadlines, Hooks::default())
}

/// [`run_via`] with test hooks.
fn run_via_with(
    route: &Route,
    host: &TestHost,
    pins: &Pins,
    deadlines: Deadlines,
    hooks: Hooks,
) -> (Vec<u8>, Watched) {
    let mut run = start_watched_via(
        route,
        &target(host.port),
        pins,
        watched_key(70, None),
        "routed",
        deadlines,
        hooks,
    );
    let mut output = Vec::new();
    run.stream.read_to_end(&mut output).unwrap();
    (output, run)
}

/// FT-1 and R9 for routes: an unpinned jump or destination is refused before
/// any packet; nothing reaches the first hop.
fn ft1_check(mutant: Option<Mutant>) -> Result<(), Violation> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(fixture)?;
    listener.set_nonblocking(true).map_err(fixture)?;
    let port = listener.local_addr().map_err(fixture)?.port();
    let hooks = removing(mutant);
    for pins in [Pins::None, Pins::Keys(Vec::new())] {
        // An unpinned jump is no leg at all.
        let jump = Leg::pinned_with(target(port), &pins, &hooks);
        if !matches!(jump, Err(crate::Error::Failure(Failure::HostKeyUnknown))) {
            return Err(fixture(format!("unexpected leg {jump:?}")));
        }
        // An unpinned destination behind a pinned jump.
        let route = Route::through(vec![
            Leg::pinned(target(port), &super::pins()).map_err(fixture)?,
        ])
        .map_err(fixture)?;
        let started = start_via(
            &route,
            &target(closed_port()),
            &software_key(1),
            &pins,
            "true",
            Deadlines::default(),
            hooks.clone(),
        );
        if !matches!(started, Err(crate::Error::Failure(Failure::HostKeyUnknown))) {
            return Err(fixture(format!(
                "unexpected result {:?}",
                started.map(|_| ())
            )));
        }
    }
    // Long enough for a wrongly spawned task to have connected.
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline {
        if listener.accept().is_ok() {
            return Err(Violation::ReachedHost);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

#[test]
fn ft1_unpinned_legs_reach_no_host() {
    holds(ft1_check(None));
}

#[test]
fn ft1_connecting_a_route_before_the_pin_check_is_caught() {
    assert_eq!(
        ft1_check(Some(Mutant::ConnectBeforePinCheck)),
        Err(Violation::ReachedHost)
    );
}

#[test]
fn ft1_a_destination_that_is_also_a_jump_is_refused() {
    let jump = TestHost::start(Behavior::Silent);
    let route = through(&[&jump]);
    let destination = target(jump.port);
    let key = software_key(1);
    assert!(matches!(
        exec_via(&route, &destination, &key, &jump.pins, "true"),
        Err(crate::Error::InvalidRoute { .. })
    ));
    let stop = AtomicBool::new(false);
    assert!(matches!(
        scan_via(&route, &destination, &jump.pins, &key, &stop),
        Err(crate::Error::InvalidRoute { .. })
    ));
    assert!(matches!(
        Forward::connect_via(&route, &destination, &key, &jump.pins),
        Err(ForwardError::Connect(Failure::Protocol))
    ));
    assert_eq!(Seen::get(&jump.seen.connections), 0);
}

#[test]
fn a_route_runs_the_command_at_the_destination_only() {
    let jump = TestHost::start(Behavior::Silent);
    let host = TestHost::start(exit_seven());
    let (output, run) = run_via(&through(&[&jump]), &host, &host.pins, Deadlines::default());
    assert_eq!(output, b"routed\n");
    assert_eq!(
        run.tunnel.wait_exit(Duration::ZERO),
        Some(TunnelExit::Remote {
            exit_status: Some(7),
            stderr_tail: Vec::new(),
        })
    );
    holds(receipt(&run.tunnel).map(|_| ()));
    holds(released_at_receipt(&run.probe));
    // The jump authenticated once and opened one channel, to the next leg:
    // no session channel and no command (C2.2).
    assert_eq!(Seen::get(&jump.seen.auths), 1);
    assert_eq!(Seen::get(&jump.seen.direct_tcpip), 1);
    assert_eq!(Seen::get(&jump.seen.sessions), 0);
    assert_eq!(Seen::get(&jump.seen.execs), 0);
    assert_eq!(Seen::get(&jump.seen.forwarding_requests), 0);
    assert_eq!(Seen::get(&host.seen.auths), 1);
    assert_eq!(Seen::get(&host.seen.execs), 1);
}

#[test]
fn three_jumps_reach_the_destination() {
    let jumps = [
        TestHost::start(Behavior::Silent),
        TestHost::start(Behavior::Silent),
        TestHost::start(Behavior::Silent),
    ];
    let host = TestHost::start(exit_seven());
    let route = through(&[&jumps[0], &jumps[1], &jumps[2]]);
    let (output, run) = run_via(&route, &host, &host.pins, Deadlines::default());
    assert_eq!(output, b"routed\n");
    holds(receipt(&run.tunnel).map(|_| ()));
    holds(released_at_receipt(&run.probe));
    let ended: Vec<_> = run
        .probe
        .events()
        .into_iter()
        .filter(|event| matches!(event, crate::hooks::Event::LegEnded(_)))
        .collect();
    assert_eq!(
        ended,
        [3, 2, 1, 0].map(crate::hooks::Event::LegEnded),
        "teardown runs from the destination outwards"
    );
    for jump in &jumps {
        assert_eq!(Seen::get(&jump.seen.auths), 1);
        assert_eq!(Seen::get(&jump.seen.sessions), 0);
    }
}

/// Runs `true` through `route` to `host` and returns the exit.
fn failed_via(route: &Route, host: &TestHost, pins: &Pins, deadlines: Deadlines) -> TunnelExit {
    let (_, run) = run_via(route, host, pins, deadlines);
    holds(receipt(&run.tunnel).map(|_| ()));
    run.tunnel.wait_exit(Duration::ZERO).unwrap()
}

/// The exit of a routed run with `mutant` removed, once its teardown settled.
fn exit_via(
    route: &Route,
    host: &TestHost,
    pins: &Pins,
    mutant: Option<Mutant>,
) -> Result<TunnelExit, Violation> {
    let (_, run) = run_via_with(route, host, pins, Deadlines::default(), removing(mutant));
    let _ = receipt(&run.tunnel)?;
    run.tunnel
        .wait_exit(Duration::ZERO)
        .ok_or_else(|| fixture("no exit"))
}

#[test]
fn a_jump_that_refuses_forwarding_is_prohibited() {
    let jump = TestHost::start(Behavior::ProhibitForwarding);
    let host = TestHost::start(exit_seven());
    assert_eq!(
        failed_via(&through(&[&jump]), &host, &host.pins, Deadlines::default()),
        TunnelExit::Jump {
            leg: 0,
            failure: JumpFailure::Prohibited,
        }
    );
    assert_eq!(Seen::get(&host.seen.connections), 0);
}

#[test]
fn a_jump_whose_next_host_is_closed_reports_it_unreachable() {
    let jump = TestHost::start(Behavior::Silent);
    let gone = TestHost::start(exit_seven());
    let pins = gone.pins.clone();
    let port = gone.port;
    drop(gone);
    let route = through(&[&jump]);
    let mut run = start_watched_via(
        &route,
        &target(port),
        &pins,
        watched_key(71, None),
        "true",
        Deadlines::default(),
        Hooks::default(),
    );
    run.stream.read_to_end(&mut Vec::new()).unwrap();
    holds(receipt(&run.tunnel).map(|_| ()));
    assert_eq!(
        run.tunnel.wait_exit(Duration::ZERO),
        Some(TunnelExit::Jump {
            leg: 0,
            failure: JumpFailure::NextUnreachable,
        })
    );
}

#[test]
fn a_jump_that_never_answers_the_channel_times_out_at_that_jump() {
    let host = TestHost::start(exit_seven());
    let jump = TestHost::start(Behavior::StallOpensTo(host.port));
    let deadlines = Deadlines {
        connect: Duration::from_secs(1),
        ..Deadlines::default()
    };
    let started = Instant::now();
    assert_eq!(
        failed_via(&through(&[&jump]), &host, &host.pins, deadlines),
        TunnelExit::Jump {
            leg: 0,
            failure: JumpFailure::ChannelTimeout,
        }
    );
    assert!(started.elapsed() < Duration::from_secs(8));
}

/// FT-3 in process: a wrong pin at a leg stops the route at that leg before
/// a user name or signature is sent there, and nothing reaches the legs
/// after it.
fn ft3_check(mutant: Option<Mutant>) -> Result<(), Violation> {
    let jump = TestHost::start(Behavior::Silent);
    let host = TestHost::start(exit_seven());
    let wrong = Leg::pinned(target(jump.port), &pins()).map_err(fixture)?;
    let route = Route::through(vec![wrong]).map_err(fixture)?;
    let exit = exit_via(&route, &host, &host.pins, mutant)?;
    // What the hosts saw is the rule; the exit is its report.
    if Seen::get(&jump.seen.auths) > 0 || Seen::get(&host.seen.connections) > 0 {
        return Err(Violation::AuthWithoutPin);
    }
    let at_jump = TunnelExit::Jump {
        leg: 0,
        failure: JumpFailure::Session(Failure::HostKeyChanged),
    };
    if exit != at_jump {
        return Err(fixture(format!("{exit:?}")));
    }
    let exit = exit_via(&through(&[&jump]), &host, &pins(), mutant)?;
    if Seen::get(&host.seen.auths) > 0 {
        return Err(Violation::AuthWithoutPin);
    }
    if exit != TunnelExit::Ssh(Failure::HostKeyChanged) {
        return Err(fixture(format!("{exit:?}")));
    }
    Ok(())
}

#[test]
fn ft3_a_wrong_pin_stops_the_route_at_its_leg() {
    holds(ft3_check(None));
}

/// FT-3's negative control: authenticating before the host-key check is
/// caught at the first leg whose key is wrong.
#[test]
fn ft3_authenticating_before_the_pin_check_is_caught() {
    assert_eq!(
        ft3_check(Some(Mutant::AcceptAnyHostKey)),
        Err(Violation::AuthWithoutPin)
    );
}

/// FT-9 in process: the jump goes away while the command runs; the exit
/// names the jump, not the destination, and the teardown settles.
#[test]
fn a_jump_that_goes_away_is_reported_as_that_jump() {
    let jump = TestHost::start(Behavior::Silent);
    let host = TestHost::start(Behavior::Silent);
    let run = start_watched_via(
        &through(&[&jump]),
        &target(host.port),
        &host.pins,
        watched_key(72, None),
        "silent",
        Deadlines::default(),
        Hooks::default(),
    );
    assert!(TestHost::wait_for(&host.seen.execs, 1, SETTLE));
    drop(jump);
    run.stream.set_read_timeout(Some(SETTLE)).unwrap();
    assert_eq!((&run.stream).read_to_end(&mut Vec::new()).unwrap(), 0);
    assert_eq!(
        run.tunnel.wait_exit(Duration::ZERO),
        Some(TunnelExit::Jump {
            leg: 0,
            failure: JumpFailure::Session(Failure::Unreachable),
        })
    );
    assert!(run.tunnel.wait_teardown(SETTLE).is_some());
}

#[test]
fn scan_via_reads_the_destination_key_without_authenticating_there() {
    let jump = TestHost::start(Behavior::Silent);
    let host = TestHost::start(Behavior::Silent);
    let route = through(&[&jump]);
    let key = software_key(73);
    let stop = AtomicBool::new(false);
    let destination = target(host.port);
    assert!(matches!(
        scan_via(&route, &destination, &Pins::None, &key, &stop),
        Ok(Scan::New(keys)) if Pins::Keys(keys.clone()) == host.pins
    ));
    assert!(matches!(
        scan_via(&route, &destination, &host.pins, &key, &stop),
        Ok(Scan::Trusted)
    ));
    assert!(matches!(
        scan_via(&route, &destination, &pins(), &key, &stop),
        Ok(Scan::Changed { .. })
    ));
    assert_eq!(Seen::get(&host.seen.auths), 0);
    assert_eq!(Seen::get(&jump.seen.auths), 3);
    assert_eq!(Seen::get(&jump.seen.sessions), 0);
    // Every jump session of a scan is ended before it returns.
    assert!(TestHost::wait_for(&jump.seen.ended, 3, SETTLE));
}

#[test]
fn scan_via_reports_a_failing_jump() {
    let jump = TestHost::start(Behavior::ProhibitForwarding);
    let host = TestHost::start(Behavior::Silent);
    let stop = AtomicBool::new(false);
    assert!(matches!(
        scan_via(
            &through(&[&jump]),
            &target(host.port),
            &Pins::None,
            &software_key(74),
            &stop
        ),
        Err(crate::Error::Jump {
            leg: 0,
            failure: JumpFailure::Prohibited,
        })
    ));
    assert_eq!(Seen::get(&host.seen.connections), 0);
}

#[test]
fn a_forward_through_a_jump_reaches_the_destination_loopback() {
    use std::io::Write as _;

    let service = TcpListener::bind("127.0.0.1:0").unwrap();
    let service_port = service.local_addr().unwrap().port();
    let serving = std::thread::spawn(move || {
        let (mut stream, _) = service.accept().unwrap();
        stream.write_all(b"through the jump\n").unwrap();
    });
    let jump = TestHost::start(Behavior::Silent);
    let host = TestHost::start(Behavior::Silent);
    let forward = Forward::connect_via(
        &through(&[&jump]),
        &target(host.port),
        &software_key(75),
        &host.pins,
    )
    .unwrap();
    let destination = crate::forward::Destination::localhost(service_port).unwrap();
    let mut stream = forward.open(destination).unwrap();
    stream.set_read_timeout(Some(SETTLE)).unwrap();
    let mut greeting = Vec::new();
    stream.read_to_end(&mut greeting).unwrap();
    serving.join().unwrap();
    assert_eq!(greeting, b"through the jump\n");
    // The jump carried one channel, to the destination's SSH port; the
    // forwarded connection is a channel of the destination's session.
    assert_eq!(Seen::get(&jump.seen.direct_tcpip), 1);
    assert_eq!(Seen::get(&host.seen.direct_tcpip), 1);
    assert_eq!(Seen::get(&jump.seen.sessions), 0);
}

#[test]
fn a_forward_through_a_prohibiting_jump_reports_the_jump() {
    let jump = TestHost::start(Behavior::ProhibitForwarding);
    let host = TestHost::start(Behavior::Silent);
    let forward = Forward::connect_via(
        &through(&[&jump]),
        &target(host.port),
        &software_key(76),
        &host.pins,
    )
    .unwrap();
    let destination = crate::forward::Destination::localhost(closed_port()).unwrap();
    assert!(matches!(
        forward.open(destination),
        Err(ForwardError::Jump {
            leg: 0,
            failure: JumpFailure::Prohibited,
        })
    ));
}
