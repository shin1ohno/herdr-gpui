//! Running a command on a host, directly or through jump hosts, and exposing
//! its standard streams as a socket pair; and scanning a host's key without
//! authenticating there.

use std::{
    os::unix::net::UnixStream,
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    time::Duration,
};

use russh::client;

use crate::{
    ClientKey, Failure, HostKey, JumpFailure, Leg, Pins, Result, Route, Target,
    classify::classify,
    config::{self, CONNECT_DEADLINE},
    exec::{self, Controls, Deadlines, Login, Request},
    handler::{self, Client, Offered, OfferedSlot},
    hooks::{Hooks, Mutant},
    runtime,
    teardown::{self, StopSignal, Teardown, TeardownSlot, TunnelId},
};

/// How often a blocked [`scan`] looks at its stop flag.
const STOP_POLL: Duration = Duration::from_millis(50);

/// What a key scan found. The scan disconnects before authentication, so an
/// unverified host never learns the user name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scan {
    /// The offered key matches a pin.
    Trusted,
    /// Nothing is pinned; these are the keys the host offered, for the user
    /// to compare by fingerprint before `KnownHosts::trust`.
    New(Vec<HostKey>),
    /// A key is pinned and the host offered a different one.
    Changed { offered: HostKey },
}

/// Connects to `target` and reports its key against `pins`, within the
/// connect deadline, observing `stop`. Blocks: call it off the UI thread.
pub fn scan(target: &Target, pins: &Pins, stop: &AtomicBool) -> Result<Scan> {
    if stop.load(Ordering::Acquire) {
        return Err(Failure::Cancelled.into());
    }
    let handle = runtime::handle()?;
    let pins = pin_list(pins);
    let target = target.clone();
    let (sender, receiver) = mpsc::sync_channel::<Result<Scan>>(1);
    let task = handle.spawn(async move {
        // The receiver is gone only when the caller stopped waiting.
        let _ = sender.send(scan_host(&target, pins).await.map_err(Into::into));
    });
    wait_scan(&task, &receiver, stop, OnStop::Abort)
}

/// [`scan`] through `route`'s jumps: each jump is connected and
/// authenticated as for [`exec_via`], with `key`, and `target`'s key is then
/// read over a `direct-tcpip` channel of the last jump, without
/// authenticating at `target`. A jump's failure is [`crate::Error::Jump`].
/// With [`Route::direct`] this is [`scan`], and `key` is not used.
///
/// A stop cuts and joins what the scan started, as a tunnel's teardown
/// does: the jumps' sessions from the last outwards, a handshake in flight,
/// and any running signature. This waits for that, within the teardown's
/// deadlines, before it returns [`Failure::Cancelled`].
pub fn scan_via(
    route: &Route,
    target: &Target,
    pins: &Pins,
    key: &ClientKey,
    stop: &AtomicBool,
) -> Result<Scan> {
    scan_via_with(
        route,
        target,
        pins,
        key,
        stop,
        Deadlines::default(),
        Hooks::default(),
    )
}

/// [`scan_via`] with its deadlines and test hooks.
pub(crate) fn scan_via_with(
    route: &Route,
    target: &Target,
    pins: &Pins,
    key: &ClientKey,
    stop: &AtomicBool,
    deadlines: Deadlines,
    hooks: Hooks,
) -> Result<Scan> {
    if route.jumps().is_empty() {
        return scan(target, pins, stop);
    }
    route.check_destination(target)?;
    if stop.load(Ordering::Acquire) {
        return Err(Failure::Cancelled.into());
    }
    let handle = runtime::handle()?;
    let pins = pin_list(pins);
    let jumps = route.jumps().to_vec();
    let key = key.clone();
    let target = target.clone();
    // The caller's flag raises this signal, which the legs observe as a
    // tunnel's legs observe `Tunnel::stop`.
    let signal = Arc::new(StopSignal::default());
    let on_stop = if hooks.removes(Mutant::AbortScanOnStop) {
        OnStop::Abort
    } else {
        OnStop::TearDown {
            signal: Arc::clone(&signal),
            within: deadlines.scan_teardown().saturating_add(STOP_POLL),
        }
    };
    let controls = Controls {
        stop: signal,
        teardown: Arc::new(TeardownSlot::default()),
        deadlines,
        hooks,
    };
    let (sender, receiver) = mpsc::sync_channel::<Result<Scan>>(1);
    let task = handle.spawn(async move {
        let scanned = exec::scan(&jumps, &key, &target, pins, &controls).await;
        // The scan's copies of the key and the pins go before the caller
        // hears of its end.
        drop((jumps, key, target, controls));
        // The receiver is gone only when the caller stopped waiting.
        let _ = sender.send(scanned.map_err(Into::into));
    });
    wait_scan(&task, &receiver, stop, on_stop)
}

fn pin_list(pins: &Pins) -> Vec<HostKey> {
    match pins {
        Pins::None => Vec::new(),
        Pins::Keys(keys) => keys.clone(),
    }
}

/// What a scan's wait does once the caller's flag is set.
enum OnStop {
    /// A direct scan holds no session: its task is aborted.
    Abort,
    /// A routed scan's jumps hold sessions: `signal` asks its task to end
    /// them, and the wait gives it `within` before aborting what is left.
    TearDown {
        signal: Arc<StopSignal>,
        within: Duration,
    },
}

/// Waits for a scan's task, looking at `stop` every [`STOP_POLL`].
fn wait_scan(
    task: &tokio::task::JoinHandle<()>,
    receiver: &mpsc::Receiver<Result<Scan>>,
    stop: &AtomicBool,
    on_stop: OnStop,
) -> Result<Scan> {
    loop {
        if stop.load(Ordering::Acquire) {
            if let OnStop::TearDown { signal, within } = &on_stop {
                signal.stop();
                // The task reports only after its legs have ended; what it
                // found no longer matters to a caller that stopped.
                let _ = receiver.recv_timeout(*within);
            }
            task.abort();
            return Err(Failure::Cancelled.into());
        }
        match receiver.recv_timeout(STOP_POLL) {
            Ok(result) => return result,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Err(Failure::Protocol.into()),
        }
    }
}

async fn scan_host(target: &Target, pins: Vec<HostKey>) -> Result<Scan, Failure> {
    let pinned = !pins.is_empty();
    let offered = OfferedSlot::default();
    let host_keys = config::scan_host_keys(&pins);
    let client = Client::new(pins, false, Arc::clone(&offered));
    let address = (target.host.clone(), target.port);
    let connecting = client::connect(config::config(host_keys), address, client);
    let outcome = tokio::time::timeout(CONNECT_DEADLINE, connecting).await;
    // The check refuses every key, so a recorded key always ends the
    // connection before authentication.
    match handler::take(&offered) {
        Some(Offered::Pinned) => return Ok(Scan::Trusted),
        Some(Offered::New(key)) => return Ok(Scan::New(vec![key])),
        Some(Offered::Changed(key)) => return Ok(Scan::Changed { offered: key }),
        Some(Offered::Refused) => return Err(Failure::HostKeyChanged),
        None => {}
    }
    Err(match outcome {
        Err(_) => Failure::Timeout,
        Ok(Err(error)) => classify(&error, None, pinned),
        // Unreachable while the check refuses every key.
        Ok(Ok(_)) => Failure::Protocol,
    })
}

/// How a tunnel ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TunnelExit {
    /// The SSH layer failed at the destination before or during the
    /// command, or the caller cancelled (`Ssh(Cancelled)`).
    Ssh(Failure),
    /// The route failed at jump `leg` (0 is the jump this device connects
    /// to): the lowest leg that failed or ended (C2.3).
    Jump { leg: usize, failure: JumpFailure },
    /// The remote command ended. `stderr_tail` is at most the last 4 KiB the
    /// command wrote to standard error; it describes the remote program and
    /// never decides an SSH failure class.
    Remote {
        exit_status: Option<u32>,
        stderr_tail: Vec<u8>,
    },
}

/// Where the tunnel's task leaves its exit for [`Tunnel::wait_exit`].
#[derive(Debug, Default)]
struct ExitSlot {
    exit: Mutex<Option<TunnelExit>>,
    ended: Condvar,
}

impl ExitSlot {
    fn set(&self, exit: TunnelExit) {
        *self.exit.lock().unwrap_or_else(PoisonError::into_inner) = Some(exit);
        self.ended.notify_all();
    }

    fn wait(&self, timeout: Duration) -> Option<TunnelExit> {
        let exit = self.exit.lock().unwrap_or_else(PoisonError::into_inner);
        let (exit, _) = self
            .ended
            .wait_timeout_while(exit, timeout, |exit| exit.is_none())
            .unwrap_or_else(PoisonError::into_inner);
        exit.clone()
    }
}

/// A running exec channel. Dropping it cancels the channel and the session
/// without blocking and without a teardown receipt; to get one, call
/// [`Tunnel::stop`] and then [`Tunnel::wait_teardown`] before dropping it.
#[derive(Debug)]
pub struct Tunnel {
    exit: Arc<ExitSlot>,
    id: TunnelId,
    stop: Arc<StopSignal>,
    task: tokio::task::JoinHandle<()>,
    teardown: Arc<TeardownSlot>,
    /// R7's mutant: dropping waits for the teardown.
    #[cfg(test)]
    blocking_drop: bool,
}

impl Tunnel {
    /// How the tunnel ended, if it has; waits at most `timeout`.
    pub fn wait_exit(&self, timeout: Duration) -> Option<TunnelExit> {
        self.exit.wait(timeout)
    }

    /// This tunnel's identity, unique within the process; its receipt
    /// carries the same one.
    pub fn id(&self) -> TunnelId {
        self.id
    }

    /// Asks the tunnel to end at its next phase boundary: a stop before the
    /// exec request is queued means it is never sent. Never blocks; the
    /// tunnel then ends its local work as it does after any other end.
    pub fn stop(&self) {
        self.stop.stop();
    }

    /// How the tunnel's local SSH work ended, once known; waits at most
    /// `timeout`. The outcome comes after [`Tunnel::wait_exit`]'s, follows
    /// every end (a normal exit included, with or without [`Tunnel::stop`]),
    /// and every call after it returns the same outcome. See
    /// [`TeardownReceipt`](crate::TeardownReceipt) for what `Complete` shows.
    pub fn wait_teardown(&self, timeout: Duration) -> Option<Teardown> {
        self.teardown.wait(self.id, timeout)
    }
}

impl Drop for Tunnel {
    /// Aborting only schedules cancellation: the task drops the session and
    /// the stream on the runtime's thread at its next await.
    fn drop(&mut self) {
        #[cfg(test)]
        if self.blocking_drop {
            self.stop();
            let _ = self.wait_teardown(Duration::from_secs(10));
        }
        self.task.abort();
    }
}

/// Runs `command` on `target` over an exec channel with no PTY and no
/// environment, authenticating with `key` and accepting only a host key in
/// `pins` (which must be [`Pins::Keys`]). Returns at once with this end of
/// a socket pair: the connection proceeds on the runtime, the remote's
/// standard output arrives on the stream, writes go to its standard input,
/// and a failure ends the stream and is reported by [`Tunnel::wait_exit`].
///
/// With [`Pins::None`] nothing is connected and the error is
/// [`Failure::HostKeyUnknown`]: only an explicit scan and trust pin a host.
pub fn exec(
    target: &Target,
    key: &ClientKey,
    pins: &Pins,
    command: &str,
) -> Result<(UnixStream, Tunnel)> {
    start(
        target,
        key,
        pins,
        command,
        Deadlines::default(),
        Hooks::default(),
    )
}

/// [`exec`] through `route`'s jumps (C2.2): each leg's key is checked
/// against its own pins before anything is sent there, and the device key
/// signs at each leg as that leg's own user. A jump opens only the
/// `direct-tcpip` channel to the next leg; the command runs at `target`. A
/// failure at a jump ends the stream and is [`TunnelExit::Jump`].
///
/// A destination whose host and port are a jump's is
/// [`crate::Error::InvalidRoute`]; with [`Pins::None`] nothing is connected,
/// as for [`exec`].
pub fn exec_via(
    route: &Route,
    target: &Target,
    key: &ClientKey,
    pins: &Pins,
    command: &str,
) -> Result<(UnixStream, Tunnel)> {
    start_via(
        route,
        target,
        key,
        pins,
        command,
        Deadlines::default(),
        Hooks::default(),
    )
}

/// [`exec`] with its deadlines and test hooks.
pub(crate) fn start(
    target: &Target,
    key: &ClientKey,
    pins: &Pins,
    command: &str,
    deadlines: Deadlines,
    hooks: Hooks,
) -> Result<(UnixStream, Tunnel)> {
    start_via(
        &Route::direct(),
        target,
        key,
        pins,
        command,
        deadlines,
        hooks,
    )
}

/// [`exec_via`] with its deadlines and test hooks. Every `Err` it returns
/// comes before the tunnel's task is spawned, so nothing reached any host.
pub(crate) fn start_via(
    route: &Route,
    target: &Target,
    key: &ClientKey,
    pins: &Pins,
    command: &str,
    deadlines: Deadlines,
    hooks: Hooks,
) -> Result<(UnixStream, Tunnel)> {
    route.check_destination(target)?;
    let destination = match pins {
        Pins::Keys(keys) if !keys.is_empty() => Leg::pinned(target.clone(), pins)?,
        Pins::Keys(_) | Pins::None => {
            if hooks.removes(Mutant::ConnectBeforePinCheck) {
                connect_anyway(route.first_hop(target));
            }
            return Err(Failure::HostKeyUnknown.into());
        }
    };
    // Carried as `Error::Io` so the public `Error`, which callers match
    // exhaustively, keeps its variants; the source is the typed error.
    let id = teardown::next_tunnel_id().map_err(std::io::Error::other)?;
    let handle = runtime::handle()?;
    let (caller, runtime_end) = UnixStream::pair()?;
    runtime_end.set_nonblocking(true)?;
    let local = {
        let _runtime = handle.enter();
        tokio::net::UnixStream::from_std(runtime_end)?
    };
    let request = Request {
        login: Login {
            jumps: route.jumps().to_vec(),
            destination,
            key: key.clone(),
        },
        command: command.to_owned(),
    };
    let exit = Arc::new(ExitSlot::default());
    let slot = Arc::clone(&exit);
    let stop = Arc::new(StopSignal::default());
    let teardown = Arc::new(TeardownSlot::default());
    #[cfg(test)]
    let blocking_drop = hooks.removes(Mutant::BlockingDrop);
    let controls = Controls {
        stop: Arc::clone(&stop),
        teardown: Arc::clone(&teardown),
        deadlines,
        hooks,
    };
    let task = handle.spawn(exec::run(
        request,
        local,
        move |ended| slot.set(ended),
        controls,
    ));
    Ok((
        caller,
        Tunnel {
            exit,
            id,
            stop,
            task,
            teardown,
            #[cfg(test)]
            blocking_drop,
        },
    ))
}

/// R9's mutant: what `exec`, or `Leg::pinned`, would do if it checked the
/// pins only after reaching the host.
#[cfg(test)]
pub(crate) fn connect_anyway(target: &Target) {
    let address = (target.host.clone(), target.port);
    if let Ok(handle) = runtime::handle() {
        handle.spawn(async move {
            let _ = tokio::net::TcpStream::connect(address).await;
        });
    }
}

/// Outside tests no mutant is ever set, so this is never called.
#[cfg(not(test))]
pub(crate) fn connect_anyway(_target: &Target) {}

#[cfg(test)]
mod tests;
