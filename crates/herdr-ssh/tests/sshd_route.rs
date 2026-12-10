//! Explicitly opt-in: routes through private OpenSSH `sshd` jump hosts, each
//! started in its own sandbox with its own host key and `authorized_keys`
//! (plan-3 FT-2 to FT-6, FT-9, FT-10, FT-12, FT-15 and the perf bound).
//! Every jump's line is the one `ClientKey::jump_line` gives; every
//! destination's is `ClientKey::authorized_keys_line`.
#![cfg(all(unix, not(target_os = "ios")))]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::disallowed_methods)]

#[allow(dead_code)]
#[path = "support/jump.rs"]
mod jump;
#[allow(dead_code)]
#[path = "../../test-support/sandbox.rs"]
mod sandbox;
#[allow(dead_code)]
#[path = "../../test-support/sshd.rs"]
mod sshd;

use std::{
    io::{Read as _, Write as _},
    net::{IpAddr, Ipv6Addr, Shutdown, TcpListener},
    sync::atomic::AtomicBool,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Result, bail, ensure};
use herdr_ssh::{
    Failure, Forward, JumpFailure, Leg, Pins, Route, Scan, Teardown, TunnelExit,
    forward::Destination,
};
use jump::{
    COMMENT, CONNECTION, Cuttable, DEADLINE, connections, count, jump_line, median, pins_of, route,
    run_via, software_key, target_of, target_on, wait_for_count,
};
use sshd::Sshd;

/// The lines that show a user name or a signature reached a host.
const AUTH_LINES: [&str; 4] = [
    "Accepted publickey",
    "Failed publickey",
    "authenticating user",
    "Invalid user",
];

fn closed_port() -> Result<u16> {
    Ok(TcpListener::bind("127.0.0.1:0")?.local_addr()?.port())
}

fn accepted(server: &Sshd) -> Result<usize> {
    Ok(count(
        server,
        &format!("Accepted publickey for {} ", Sshd::user()?),
    ))
}

fn auth_lines(server: &Sshd) -> usize {
    AUTH_LINES.iter().map(|needle| count(server, needle)).sum()
}

/// A destination whose line is `ClientKey::authorized_keys_line`.
fn destination(key: &herdr_ssh::ClientKey) -> Result<Sshd> {
    Sshd::start(&key.authorized_keys_line(COMMENT), "ed25519")
}

#[test]
#[ignore = "requires explicit HERDR_TEST_SSHD and HERDR_TEST_SSH_KEYGEN"]
fn ft2_exec_via_one_jump_is_byte_exact() -> Result<()> {
    let key = software_key(31);
    let host = destination(&key)?;
    let target = target_of(&host)?;
    let jump = Sshd::start(&jump_line(&key, &[&target])?, "ed25519")?;
    let route = route(&[&target_of(&jump)?])?;
    let pins = pins_of(&target)?;
    let (mut stream, tunnel) = herdr_ssh::exec_via(
        &route,
        &target,
        &key,
        &pins,
        "/bin/cat; printf diagnostic >&2; exit 7",
    )?;
    stream.set_read_timeout(Some(DEADLINE))?;
    stream.set_write_timeout(Some(DEADLINE))?;
    let payload = b"herdr-routed-ssh\n\0\xff";
    stream.write_all(payload)?;
    stream.shutdown(Shutdown::Write)?;
    let mut output = Vec::new();
    stream.read_to_end(&mut output)?;
    ensure!(output == payload, "{output:?}");
    let exit = tunnel.wait_exit(Duration::ZERO);
    ensure!(
        exit == Some(TunnelExit::Remote {
            exit_status: Some(7),
            stderr_tail: b"diagnostic".to_vec()
        }),
        "{exit:?}"
    );
    ensure!(matches!(
        tunnel.wait_teardown(DEADLINE),
        Some(Teardown::Complete(_))
    ));
    ensure!(accepted(&jump)? == 1, "{}", jump.log());
    ensure!(accepted(&host)? == 1, "{}", host.log());
    Ok(())
}

#[test]
#[ignore = "requires explicit HERDR_TEST_SSHD and HERDR_TEST_SSH_KEYGEN"]
fn ft3_a_wrong_pin_stops_the_route_before_any_user_or_signature() -> Result<()> {
    let key = software_key(32);
    let host = destination(&key)?;
    let target = target_of(&host)?;
    let jump = Sshd::start(&jump_line(&key, &[&target])?, "ed25519")?;
    let jump_target = target_of(&jump)?;
    let jump_pins = pins_of(&jump_target)?;
    let other = destination(&key)?;
    let wrong = pins_of(&target_of(&other)?)?;

    // A wrong pin for J: nothing reaches T, and J sees no user or signature.
    let before = connections(&host);
    let wrong_jump = Route::through(vec![Leg::pinned(jump_target.clone(), &wrong)?])?;
    let (_, exit) = run_via(&wrong_jump, &target, &key, &wrong, "true")?;
    // The logs are the rule; the exit is its report, so they come first.
    ensure!(
        auth_lines(&jump) == 0,
        "J saw a user or signature before its key was checked:\n{}",
        jump.log()
    );
    ensure!(
        count(&host, CONNECTION) == before,
        "T was reached behind a refused J:\n{}",
        host.log()
    );
    ensure!(
        exit == Some(TunnelExit::Jump {
            leg: 0,
            failure: JumpFailure::Session(Failure::HostKeyChanged)
        }),
        "{exit:?}"
    );

    // A wrong pin for T: T is reached, and sees no user or signature.
    let through_jump = Route::through(vec![Leg::pinned(jump_target, &jump_pins)?])?;
    let (_, exit) = run_via(&through_jump, &target, &key, &wrong, "true")?;
    ensure!(
        wait_for_count(&host, CONNECTION, before + 1),
        "positive control: T was never reached:\n{}",
        host.log()
    );
    ensure!(
        auth_lines(&host) == 0,
        "T saw a user or signature before its key was checked:\n{}",
        host.log()
    );
    ensure!(
        exit == Some(TunnelExit::Ssh(Failure::HostKeyChanged)),
        "{exit:?}"
    );
    ensure!(accepted(&jump)? == 1, "{}", jump.log());
    Ok(())
}

#[test]
#[ignore = "requires explicit HERDR_TEST_SSHD and HERDR_TEST_SSH_KEYGEN"]
fn ft4_jump_refusals_are_typed() -> Result<()> {
    let key = software_key(33);
    let host = destination(&key)?;
    let target = target_of(&host)?;
    let pins = pins_of(&target)?;
    let prohibited = Some(TunnelExit::Jump {
        leg: 0,
        failure: JumpFailure::Prohibited,
    });

    // J with the plain `restrict` line.
    let plain = destination(&key)?;
    let (_, exit) = run_via(
        &route(&[&target_of(&plain)?])?,
        &target,
        &key,
        &pins,
        "true",
    )?;
    eprintln!("FT-4 plain restrict: {exit:?}\n{}", plain.log());
    ensure!(exit == prohibited, "{exit:?}");
    ensure!(count(&plain, "refused local port forward") == 1);

    // J whose `permitopen` names another port.
    let elsewhere = target_on(closed_port()?)?;
    let other = Sshd::start(&jump_line(&key, &[&elsewhere])?, "ed25519")?;
    let (_, exit) = run_via(
        &route(&[&target_of(&other)?])?,
        &target,
        &key,
        &pins,
        "true",
    )?;
    eprintln!("FT-4 other permitopen: {exit:?}\n{}", other.log());
    ensure!(exit == prohibited, "{exit:?}");
    ensure!(count(&other, "but the request was denied") == 1);

    // T stopped.
    let jump = Sshd::start(&jump_line(&key, &[&target])?, "ed25519")?;
    let through = route(&[&target_of(&jump)?])?;
    drop(host);
    let (_, exit) = run_via(&through, &target, &key, &pins, "true")?;
    eprintln!("FT-4 T stopped: {exit:?}\n{}", jump.log());
    ensure!(
        exit == Some(TunnelExit::Jump {
            leg: 0,
            failure: JumpFailure::NextUnreachable
        }),
        "{exit:?}"
    );
    Ok(())
}

#[test]
#[ignore = "requires explicit HERDR_TEST_SSHD and HERDR_TEST_SSH_KEYGEN"]
fn ft5_two_jumps_authenticate_once_each() -> Result<()> {
    let key = software_key(34);
    let host = destination(&key)?;
    let target = target_of(&host)?;
    let second = Sshd::start(&jump_line(&key, &[&target])?, "ed25519")?;
    let second_target = target_of(&second)?;
    let first = Sshd::start(&jump_line(&key, &[&second_target])?, "ed25519")?;
    let first_target = target_of(&first)?;
    let pins = pins_of(&target)?;
    let (output, exit) = run_via(
        &route(&[&first_target, &second_target])?,
        &target,
        &key,
        &pins,
        "printf two-jumps",
    )?;
    ensure!(output == b"two-jumps", "{output:?}");
    ensure!(
        exit == Some(TunnelExit::Remote {
            exit_status: Some(0),
            stderr_tail: Vec::new()
        }),
        "{exit:?}"
    );
    for server in [&first, &second, &host] {
        ensure!(accepted(server)? == 1, "{}", server.log());
    }
    // J1's line permits only J2: J1 straight to T is refused.
    let (_, exit) = run_via(&route(&[&first_target])?, &target, &key, &pins, "true")?;
    ensure!(
        exit == Some(TunnelExit::Jump {
            leg: 0,
            failure: JumpFailure::Prohibited
        }),
        "{exit:?}"
    );
    Ok(())
}

#[test]
#[ignore = "requires explicit HERDR_TEST_SSHD and HERDR_TEST_SSH_KEYGEN"]
fn ft6_scan_via_never_authenticates_at_the_destination() -> Result<()> {
    let key = software_key(35);
    let host = destination(&key)?;
    let target = target_of(&host)?;
    let jump = Sshd::start(&jump_line(&key, &[&target])?, "ed25519")?;
    let route = route(&[&target_of(&jump)?])?;
    let stop = AtomicBool::new(false);
    let before = connections(&host);
    let Scan::New(keys) = herdr_ssh::scan_via(&route, &target, &Pins::None, &key, &stop)? else {
        bail!("an unpinned destination must be new");
    };
    let pins = Pins::Keys(keys);
    ensure!(herdr_ssh::scan_via(&route, &target, &pins, &key, &stop)? == Scan::Trusted);
    let other = destination(&key)?;
    let wrong = pins_of(&target_of(&other)?)?;
    let changed = herdr_ssh::scan_via(&route, &target, &wrong, &key, &stop)?;
    ensure!(matches!(changed, Scan::Changed { .. }), "{changed:?}");
    ensure!(
        wait_for_count(&host, CONNECTION, before + 3),
        "positive control: the three scans did not reach T:\n{}",
        host.log()
    );
    ensure!(auth_lines(&host) == 0, "{}", host.log());
    ensure!(accepted(&jump)? == 3, "{}", jump.log());
    // The scans' pins work for the routed exec.
    let (output, _) = run_via(&route, &target, &key, &pins, "printf scanned")?;
    ensure!(output == b"scanned");
    Ok(())
}

#[test]
#[ignore = "requires explicit HERDR_TEST_SSHD and HERDR_TEST_SSH_KEYGEN"]
fn ft9_a_dropped_jump_is_reported_as_that_jump() -> Result<()> {
    let key = software_key(36);
    let host = destination(&key)?;
    let target = target_of(&host)?;
    let jump = Sshd::start(&jump_line(&key, &[&target])?, "ed25519")?;
    // A relay in front of J, cut as a network that goes away: killing J's
    // listening sshd would leave its per-connection child running.
    let relay = Cuttable::start(jump.port())?;
    let jump_pins = pins_of(&target_of(&jump)?)?;
    let route = Route::through(vec![Leg::pinned(target_on(relay.port)?, &jump_pins)?])?;
    let (mut stream, tunnel) = herdr_ssh::exec_via(
        &route,
        &target,
        &key,
        &pins_of(&target)?,
        "printf started; sleep 30",
    )?;
    stream.set_read_timeout(Some(DEADLINE))?;
    let mut started = [0; 7];
    stream.read_exact(&mut started)?;
    ensure!(&started == b"started");
    let cut = Instant::now();
    relay.cut();
    let mut rest = Vec::new();
    let ended = stream.read_to_end(&mut rest);
    let closed = cut.elapsed();
    let exit = tunnel.wait_exit(DEADLINE);
    eprintln!("FT-9: stream ended {ended:?} {closed:?} after the cut; exit {exit:?}");
    ensure!(
        exit == Some(TunnelExit::Jump {
            leg: 0,
            failure: JumpFailure::Session(Failure::Unreachable)
        }),
        "{exit:?}"
    );
    // The stream-close bound: the end is seen and attributed within the
    // 1 s attribution wait plus margin.
    ensure!(closed < Duration::from_secs(5), "{closed:?}");
    ensure!(
        tunnel.wait_teardown(DEADLINE).is_some(),
        "the teardown did not settle"
    );
    Ok(())
}

/// A loopback TCP service that writes `greeting` to each connection.
fn greeter(greeting: &'static [u8]) -> Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let _ = stream.write_all(greeting);
        }
    });
    Ok(port)
}

#[test]
#[ignore = "requires explicit HERDR_TEST_SSHD and HERDR_TEST_SSH_KEYGEN"]
fn ft10_jump_legs_open_no_session() -> Result<()> {
    let key = software_key(37);
    let marker_dir = tempfile::tempdir()?;
    let marker = marker_dir.path().join("exec-ran");
    // T allows forwarding to its loopback, for `connect_via`.
    let host_line =
        key.authorized_keys_line(COMMENT)
            .replacen("restrict ", "restrict,port-forwarding ", 1);
    let host = Sshd::start(&host_line, "ed25519")?;
    let target = target_of(&host)?;
    let forced = format!(
        "command=\"/usr/bin/touch {}; exit 1\",{}",
        marker.display(),
        jump_line(&key, &[&target])?
    );
    let jump = Sshd::start(&forced, "ed25519")?;
    let jump_target = target_of(&jump)?;
    let route = route(&[&jump_target])?;
    let pins = pins_of(&target)?;

    let (output, _) = run_via(&route, &target, &key, &pins, "printf routed")?;
    ensure!(output == b"routed", "{output:?}");
    let scan = herdr_ssh::scan_via(&route, &target, &pins, &key, &AtomicBool::new(false))?;
    ensure!(scan == Scan::Trusted, "{scan:?}");
    let forward = Forward::connect_via(&route, &target, &key, &pins)?;
    let mut stream = forward.open(Destination::localhost(greeter(b"forwarded")?)?)?;
    stream.set_read_timeout(Some(DEADLINE))?;
    let mut greeting = Vec::new();
    stream.read_to_end(&mut greeting)?;
    ensure!(greeting == b"forwarded", "{greeting:?}");
    drop(forward);
    ensure!(accepted(&jump)? == 3, "{}", jump.log());
    ensure!(
        !marker.exists(),
        "a jump leg opened a session:\n{}",
        jump.log()
    );

    // Positive control: a session at J runs the forced command.
    let (_, exit) = run_via(
        &Route::direct(),
        &jump_target,
        &key,
        &pins_of(&jump_target)?,
        "true",
    )?;
    ensure!(
        marker.exists(),
        "positive control: the forced command did not run ({exit:?})"
    );
    Ok(())
}

#[test]
#[ignore = "requires explicit HERDR_TEST_SSHD and HERDR_TEST_SSH_KEYGEN"]
fn ft12_an_unread_route_stalls_and_resumes() -> Result<()> {
    const SIZE: usize = 67_108_864;
    let key = software_key(39);
    let host = destination(&key)?;
    let target = target_of(&host)?;
    let jump = Sshd::start(&jump_line(&key, &[&target])?, "ed25519")?;
    let route = route(&[&target_of(&jump)?])?;
    let (mut stream, tunnel) = herdr_ssh::exec_via(
        &route,
        &target,
        &key,
        &pins_of(&target)?,
        "/usr/bin/head -c 67108864 /dev/zero",
    )?;
    stream.set_read_timeout(Some(DEADLINE))?;
    thread::sleep(Duration::from_secs(5));
    let mut total = 0;
    let mut buffer = vec![0; 1 << 16];
    loop {
        let read = stream.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        ensure!(buffer[..read].iter().all(|byte| *byte == 0));
        total += read;
    }
    ensure!(total == SIZE, "{total} bytes");
    let exit = tunnel.wait_exit(Duration::ZERO);
    ensure!(
        exit == Some(TunnelExit::Remote {
            exit_status: Some(0),
            stderr_tail: Vec::new()
        }),
        "{exit:?}"
    );
    Ok(())
}

#[test]
#[ignore = "requires explicit HERDR_TEST_SSHD and HERDR_TEST_SSH_KEYGEN"]
fn ft15_an_ipv6_destination_is_bracketed() -> Result<()> {
    if let Err(error) = TcpListener::bind("[::1]:0") {
        eprintln!("FT-15 skipped: this runner cannot listen on ::1 ({error})");
        return Ok(());
    }
    let key = software_key(40);
    let host = Sshd::start_on(
        IpAddr::V6(Ipv6Addr::LOCALHOST),
        &key.authorized_keys_line(COMMENT),
        "ed25519",
        "",
    )?;
    let target = target_of(&host)?;
    let line = jump_line(&key, &[&target])?;
    let permit = format!("permitopen=\"[::1]:{}\"", host.port());
    ensure!(line.contains(&permit), "{line}");
    eprintln!(
        "FT-15: J's line options: {}",
        line.split(' ').next().unwrap_or("")
    );
    let jump = Sshd::start(&line, "ed25519")?;
    let (output, exit) = run_via(
        &route(&[&target_of(&jump)?])?,
        &target,
        &key,
        &pins_of(&target)?,
        "printf six",
    )?;
    ensure!(output == b"six", "{output:?} {exit:?}\n{}", jump.log());
    ensure!(accepted(&host)? == 1, "{}", host.log());
    // L3's record: T's own lines for the connection J made to [::1].
    for line in host
        .log()
        .lines()
        .filter(|line| line.contains("Connection from ::1") || line.contains("Accepted publickey"))
    {
        eprintln!("L3 FT-15 T sshd.log: {line}");
    }
    Ok(())
}

/// The wall time of one `exec` of `true` through `route`, to its exit.
fn timed(route: &Route, host: &Sshd, key: &herdr_ssh::ClientKey, pins: &Pins) -> Result<Duration> {
    let target = target_of(host)?;
    let started = Instant::now();
    let (mut stream, tunnel) = herdr_ssh::exec_via(route, &target, key, pins, "true")?;
    stream.set_read_timeout(Some(DEADLINE))?;
    stream.read_to_end(&mut Vec::new())?;
    let exit = tunnel.wait_exit(DEADLINE);
    let elapsed = started.elapsed();
    ensure!(
        exit == Some(TunnelExit::Remote {
            exit_status: Some(0),
            stderr_tail: Vec::new()
        }),
        "{exit:?}"
    );
    ensure!(tunnel.wait_teardown(DEADLINE).is_some());
    Ok(elapsed)
}

#[test]
#[ignore = "requires explicit HERDR_TEST_SSHD and HERDR_TEST_SSH_KEYGEN"]
fn perf_jumps_stay_within_their_bounds() -> Result<()> {
    const RUNS: usize = 5;
    let key = software_key(41);
    let host = destination(&key)?;
    let target = target_of(&host)?;
    let pins = pins_of(&target)?;
    let third = Sshd::start(&jump_line(&key, &[&target])?, "ed25519")?;
    let third_target = target_of(&third)?;
    let second = Sshd::start(&jump_line(&key, &[&third_target])?, "ed25519")?;
    let second_target = target_of(&second)?;
    let first = Sshd::start(&jump_line(&key, &[&second_target, &target])?, "ed25519")?;
    let first_target = target_of(&first)?;
    let one = route(&[&first_target])?;
    let three = route(&[&first_target, &second_target, &third_target])?;
    let direct = Route::direct();
    // One unmeasured run warms the runtime and the sshd binaries' pages.
    timed(&direct, &host, &key, &pins)?;
    let samples = |route: &Route| -> Result<Vec<Duration>> {
        (0..RUNS)
            .map(|_| timed(route, &host, &key, &pins))
            .collect()
    };
    let millis = |samples: &[Duration]| samples.iter().map(Duration::as_millis).collect::<Vec<_>>();
    // The baseline first, on the same runner.
    let direct_samples = samples(&direct)?;
    let one_samples = samples(&one)?;
    let three_samples = samples(&three)?;
    let baseline = median(direct_samples.clone());
    let one = median(one_samples.clone());
    let three = median(three_samples.clone());
    eprintln!(
        "perf (ms, median of {RUNS}): direct {} {:?}; 1 jump {} {:?}; 3 jumps {} {:?}",
        baseline.as_millis(),
        millis(&direct_samples),
        one.as_millis(),
        millis(&one_samples),
        three.as_millis(),
        millis(&three_samples),
    );
    ensure!(
        one <= baseline + Duration::from_millis(500),
        "1 jump {one:?} against {baseline:?}"
    );
    ensure!(
        three <= baseline + Duration::from_millis(1500),
        "3 jumps {three:?} against {baseline:?}"
    );
    Ok(())
}
