//! Shared by the private-sshd route tests (`sshd_route.rs`,
//! `sshd_jump_line.rs`): the device key, trusted pins, jump lines made by
//! `ClientKey::jump_line`, a relay the test can cut, and reading `sshd.log`.

use std::{
    collections::BTreeSet,
    io::Read as _,
    net::{Shutdown, TcpListener, TcpStream},
    sync::{Arc, Mutex, atomic::AtomicBool},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Result, bail};
use herdr_ssh::{ClientKey, Leg, PermitOpen, PermitSet, Pins, Route, Scan, Target, TunnelExit};
use p256::ecdsa::{Signature, SigningKey, signature::Signer as _};

use super::sshd::Sshd;

pub const DEADLINE: Duration = Duration::from_secs(15);
pub const COMMENT: &str = "herdr-jump-test";

pub fn software_key(seed: u8) -> ClientKey {
    let signing = SigningKey::from_slice(&[seed; 32]).unwrap();
    let public = signing
        .verifying_key()
        .to_sec1_point(false)
        .as_bytes()
        .to_vec();
    ClientKey::new(public, move |message| {
        let signature: Signature = signing.sign(message);
        Ok(signature.to_bytes().into())
    })
    .unwrap()
}

/// The jump line `ClientKey::jump_line` gives for `next`.
pub fn jump_line(key: &ClientKey, next: &[&Target]) -> Result<String> {
    let permits: BTreeSet<PermitOpen> = next.iter().map(|target| PermitOpen::to(target)).collect();
    let Some(permits) = PermitSet::new(permits) else {
        bail!("a jump line needs a next host");
    };
    Ok(key.jump_line(COMMENT, &permits)?)
}

pub fn target_of(server: &Sshd) -> Result<Target> {
    Ok(Target::parse(&server.target()?)?)
}

/// `server` reached on `port` (a relay's, or its own).
pub fn target_on(port: u16) -> Result<Target> {
    Ok(Target::parse(&format!(
        "{}@127.0.0.1:{port}",
        Sshd::user()?
    ))?)
}

/// The host's key, scanned directly as the app's first trust does.
pub fn pins_of(target: &Target) -> Result<Pins> {
    let Scan::New(keys) = herdr_ssh::scan(target, &Pins::None, &AtomicBool::new(false))? else {
        bail!("a new private host must require trust");
    };
    Ok(Pins::Keys(keys))
}

pub fn leg(target: &Target) -> Result<Leg> {
    Ok(Leg::pinned(target.clone(), &pins_of(target)?)?)
}

pub fn route(jumps: &[&Target]) -> Result<Route> {
    let legs = jumps
        .iter()
        .map(|target| leg(target))
        .collect::<Result<Vec<_>>>()?;
    Ok(Route::through(legs)?)
}

/// Runs `command` through `route` and returns its output and exit.
pub fn run_via(
    route: &Route,
    target: &Target,
    key: &ClientKey,
    pins: &Pins,
    command: &str,
) -> Result<(Vec<u8>, Option<TunnelExit>)> {
    let (mut stream, tunnel) = herdr_ssh::exec_via(route, target, key, pins, command)?;
    stream.set_read_timeout(Some(DEADLINE))?;
    let mut output = Vec::new();
    stream.read_to_end(&mut output)?;
    let exit = tunnel.wait_exit(Duration::ZERO);
    if tunnel.wait_teardown(DEADLINE).is_none() {
        bail!("the teardown did not settle");
    }
    Ok((output, exit))
}

/// How many lines of `server`'s log contain `needle`.
pub fn count(server: &Sshd, needle: &str) -> usize {
    server
        .log()
        .lines()
        .filter(|line| line.contains(needle))
        .count()
}

/// The lines of `server`'s log after the first `skip`.
pub fn lines_after(server: &Sshd, skip: usize) -> Vec<String> {
    server.log().lines().skip(skip).map(str::to_owned).collect()
}

/// Waits until `server`'s log has a line containing `needle`; sshd writes
/// some lines only as the connection ends.
pub fn wait_for_log(server: &Sshd, needle: &str) -> bool {
    wait_for_count(server, needle, 1)
}

/// Waits until `server`'s log has at least `at_least` lines containing
/// `needle`.
pub fn wait_for_count(server: &Sshd, needle: &str, at_least: usize) -> bool {
    let started = Instant::now();
    while started.elapsed() < DEADLINE {
        if count(server, needle) >= at_least {
            return true;
        }
        thread::sleep(Duration::from_millis(50));
    }
    false
}

/// The TCP connections `server` has logged so far. The fixture's readiness
/// probe is one of them (it closes before key exchange), so this waits for
/// its line first and a later count above this one is a new connection.
pub fn connections(server: &Sshd) -> usize {
    wait_for_log(server, CONNECTION);
    count(server, CONNECTION)
}

/// sshd's line for each accepted TCP connection.
pub const CONNECTION: &str = "Connection from";

/// A TCP relay in front of a private sshd that the test can cut, as a
/// network that goes away (killing a listening sshd would leave its
/// per-connection children running).
pub struct Cuttable {
    pub port: u16,
    open: Arc<Mutex<Vec<TcpStream>>>,
}

impl Cuttable {
    pub fn start(to: u16) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        let open = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&open);
        thread::spawn(move || {
            for client in listener.incoming() {
                let Ok(client) = client else { return };
                let Ok(server) = TcpStream::connect(("127.0.0.1", to)) else {
                    return;
                };
                {
                    let mut kept = kept.lock().unwrap();
                    kept.push(client.try_clone().unwrap());
                    kept.push(server.try_clone().unwrap());
                }
                for (mut from, mut to) in [
                    (client.try_clone().unwrap(), server.try_clone().unwrap()),
                    (server, client),
                ] {
                    thread::spawn(move || {
                        let _ = std::io::copy(&mut from, &mut to);
                        let _ = to.shutdown(Shutdown::Write);
                    });
                }
            }
        });
        Ok(Self { port, open })
    }

    pub fn cut(&self) {
        for stream in self.open.lock().unwrap().drain(..) {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}

/// The median of `samples`, which must not be empty.
pub fn median(mut samples: Vec<Duration>) -> Duration {
    samples.sort();
    samples[samples.len() / 2]
}
