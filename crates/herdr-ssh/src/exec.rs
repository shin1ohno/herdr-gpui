//! One exec tunnel on the runtime: connect every leg of its route,
//! authenticate, open a session channel at the destination, run the
//! command, pump its standard streams, and end the local SSH work so that a
//! [`TeardownReceipt`](crate::TeardownReceipt) can vouch for it (`close`).
//! Connecting a route's legs (`legs`), authenticating, and the teardown are
//! shared with `forward` and the routed scan, so every kind of connection
//! keeps one policy.

use std::{collections::VecDeque, sync::Arc, time::Duration};

use russh::{
    Channel, ChannelMsg, ChannelWriteHalf,
    client::{AuthResult, Handle, Msg},
};
use tokio::{
    io::AsyncWriteExt as _,
    net::{
        UnixStream,
        unix::{OwnedReadHalf, OwnedWriteHalf},
    },
    task::JoinHandle,
    time::{sleep_until, timeout},
};

use crate::{
    ClientKey, Failure, Leg, TunnelExit,
    classify::classify,
    client_key::SignerError,
    config::{CONNECT_DEADLINE, SETUP_DEADLINE},
    handler::Client,
    hooks::{Event, Holder, Hooks, Mutant},
    teardown::{Fuse, Outcome, SignTracker, StopSignal, TeardownSlot},
    transport::KillSwitch,
};

pub(crate) mod close;
mod legs;

pub(crate) use legs::{Ended, attribute, connect, scan};

/// How long to wait for russh's reason once the session has ended, and for
/// a lower leg of a route to report its end (C2.3).
const SESSION_END_WAIT: Duration = Duration::from_secs(1);
/// How long the teardown waits for the session task to end, and separately
/// for running signing closures, before it settles `Unproven`.
pub(crate) const TEARDOWN_DEADLINE: Duration = Duration::from_secs(5);
/// How long the host gets to act on the disconnect before the teardown cuts
/// the transport, within [`TEARDOWN_DEADLINE`].
const DISCONNECT_GRACE: Duration = Duration::from_secs(1);
/// The most standard error kept, as the desktop keeps of `ssh`'s.
pub(crate) const STDERR_TAIL: usize = 4096;
/// The extended data stream that carries standard error (RFC 4254).
const STDERR: u32 = 1;

/// Where a connection goes and how it proves itself: the jumps, the
/// destination, each with its pins, and the client key. The teardown drops
/// it (condition 4).
pub(crate) struct Login {
    /// First contacted first; empty for a direct connection.
    pub(crate) jumps: Vec<Leg>,
    pub(crate) destination: Leg,
    pub(crate) key: ClientKey,
}

impl Login {
    /// Every leg in order: the jumps, then the destination.
    pub(crate) fn legs(&self) -> impl Iterator<Item = &Leg> {
        self.jumps.iter().chain(std::iter::once(&self.destination))
    }
}

pub(crate) struct Request {
    pub(crate) login: Login,
    pub(crate) command: String,
}

/// The tunnel's deadlines; tests shorten them. `connect` and `setup` apply
/// to each leg of a route; `join` is the whole teardown's.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Deadlines {
    pub(crate) connect: Duration,
    pub(crate) setup: Duration,
    pub(crate) disconnect: Duration,
    /// For the session tasks, from the start of the teardown.
    pub(crate) join: Duration,
    /// For running signing closures, after the session tasks have ended.
    pub(crate) signers: Duration,
}

impl Default for Deadlines {
    fn default() -> Self {
        Self {
            connect: CONNECT_DEADLINE,
            setup: SETUP_DEADLINE,
            disconnect: DISCONNECT_GRACE,
            join: TEARDOWN_DEADLINE,
            signers: TEARDOWN_DEADLINE,
        }
    }
}

impl Deadlines {
    /// The longest a stopped routed scan takes to end what it started: a
    /// handshake cut and driven to its end, the wait for a lower leg's
    /// report, then the teardown's joins and signers.
    pub(crate) fn scan_teardown(&self) -> Duration {
        self.join
            .saturating_add(SESSION_END_WAIT)
            .saturating_add(self.join)
            .saturating_add(self.signers)
    }
}

/// What the tunnel's task shares with its [`Tunnel`](crate::Tunnel).
pub(crate) struct Controls {
    pub(crate) stop: Arc<StopSignal>,
    pub(crate) teardown: Arc<TeardownSlot>,
    pub(crate) deadlines: Deadlines,
    pub(crate) hooks: Hooks,
}

/// What the tunnel started and must end before it can give a receipt.
#[derive(Default)]
pub(crate) struct Started {
    /// What each leg started, leg 0 first; the destination's is last once
    /// it began.
    pub(crate) legs: Vec<LegStarted>,
    /// Tasks that hold a channel's write half, and so a sender into the
    /// destination's session task: the exec input forwarder, or a forward's
    /// relays.
    pub(crate) helpers: Vec<AbortOnDrop>,
}

/// What one leg of the route started.
#[derive(Default)]
pub(crate) struct LegStarted {
    /// Cuts the stream the leg's session task owns.
    pub(crate) transport: Option<Arc<KillSwitch>>,
    pub(crate) session: Option<Session>,
    /// A session task may run that this tunnel can no longer join.
    unjoined: bool,
}

impl Started {
    /// The leg started last: the destination's, once the route reached it.
    pub(crate) fn last_mut(&mut self) -> Option<&mut LegStarted> {
        self.legs.last_mut()
    }
}

/// Runs the tunnel to its end. `record` receives the exit before the
/// caller's stream closes, so a caller that reads end-of-stream finds it.
/// The teardown outcome is settled last, after the stream has closed.
pub(crate) async fn run(
    request: Request,
    local: UnixStream,
    record: impl FnOnce(TunnelExit) + Send,
    controls: Controls,
) {
    let on_drop = if controls.hooks.removes(Mutant::CompleteOnPanic) {
        Outcome::Complete
    } else {
        Outcome::Unproven
    };
    let fuse = Fuse::new(Arc::clone(&controls.teardown), on_drop);
    // One tracker for every leg's signer (C2.5), so the teardown waits for
    // a signature at any leg.
    let signers = SignTracker::default();
    let mut started = Started::default();
    let Request { login, command } = request;
    let (local_read, mut local_write) = local.into_split();
    let exit = tunnel(
        &login,
        &command,
        &controls,
        &signers,
        &mut started,
        local_read,
        &mut local_write,
    )
    .await;
    match &exit {
        TunnelExit::Ssh(failure) => tracing::info!(category = "ssh", ?failure, "ssh tunnel failed"),
        TunnelExit::Jump { leg, failure } => {
            tracing::info!(
                category = "ssh",
                leg,
                ?failure,
                "ssh tunnel failed at a jump"
            );
        }
        TunnelExit::Remote { exit_status, .. } => {
            tracing::debug!(category = "ssh", ?exit_status, "remote command ended");
        }
    }
    if controls.hooks.removes(Mutant::ReceiptBeforeExit) {
        let outcome = close::close(started, login, &signers, &controls).await;
        fuse.settle(outcome);
        record(exit);
        controls.hooks.record(Event::ExitRecorded);
        return;
    }
    record(exit);
    controls.hooks.record(Event::ExitRecorded);
    drop(local_write);
    let outcome = close::close(started, login, &signers, &controls).await;
    fuse.settle(outcome);
}

async fn tunnel(
    login: &Login,
    command: &str,
    controls: &Controls,
    signers: &SignTracker,
    started: &mut Started,
    local_read: OwnedReadHalf,
    local_write: &mut OwnedWriteHalf,
) -> TunnelExit {
    let ended = match open(login, command, controls, signers, started).await {
        Ok(channel) => match pump(controls, started, channel, local_read, local_write).await {
            TunnelExit::Ssh(failure) => Ended::Destination(failure),
            exit => return exit,
        },
        Err(ended) => ended,
    };
    attribute(started, ended, login.jumps.len()).await.exit()
}

async fn open(
    login: &Login,
    command: &str,
    controls: &Controls,
    signers: &SignTracker,
    started: &mut Started,
) -> Result<Channel<Msg>, Ended> {
    let setup_by = connect(login, controls, signers, started).await?;
    let Some(session) = started.last_mut().and_then(|leg| leg.session.as_mut()) else {
        // `connect` keeps the destination's session whenever it succeeds.
        return Err(Ended::Destination(Failure::Protocol));
    };
    let observe_stop = !controls.hooks.removes(Mutant::IgnoreStopInSetup);
    let channel = tokio::select! {
        biased;
        () = controls.stop.stopped(), if observe_stop => Err(Failure::Cancelled),
        () = sleep_until(setup_by) => Err(Failure::Timeout),
        channel = exec_channel(session, command, controls) => channel,
    };
    channel.map_err(Ended::Destination)
}

/// Authenticates as `user` with the client key, public key only. The
/// signer is counted by `signers`, so the teardown waits for it.
async fn authenticate(
    session: &mut Session,
    user: &str,
    key: &ClientKey,
    controls: &Controls,
    signers: &SignTracker,
) -> Result<(), Failure> {
    let public_key = key.public_key().map_err(|_| Failure::Auth)?;
    let mut signer = key.signer(signers.clone());
    // Public key only, never a fallback (`BatchMode`). `partial_success`
    // asks for a second method, so it is a failure too.
    match session
        .handle
        .authenticate_publickey_with(user, public_key, None, &mut signer)
        .await
    {
        Ok(AuthResult::Success) => {}
        // The session may have ended (the host or the network cut it while
        // authenticating): its end is observed here, once, and the teardown
        // then counts the session as joined.
        Ok(AuthResult::Failure { .. }) => {
            controls.hooks.record(Event::AuthEnded);
            if controls.hooks.removes(Mutant::SkipAuthSessionError) {
                return Err(Failure::Auth);
            }
            return Err(session_error(session).await.unwrap_or(Failure::Auth));
        }
        Err(SignerError::Send(_)) => {
            controls.hooks.record(Event::AuthEnded);
            if controls.hooks.removes(Mutant::SkipAuthSessionError) {
                return Err(Failure::Unreachable);
            }
            return Err(session_error(session).await.unwrap_or(Failure::Unreachable));
        }
        Err(SignerError::Sign(_) | SignerError::Join(_)) => return Err(Failure::Auth),
    }
    Ok(())
}

async fn exec_channel(
    session: &mut Session,
    command: &str,
    controls: &Controls,
) -> Result<Channel<Msg>, Failure> {
    let channel = match session.handle.channel_open_session().await {
        Ok(channel) => channel,
        Err(error) => {
            let failure = session_error(session).await;
            return Err(failure.unwrap_or_else(|| classify(&error, None, true)));
        }
    };
    // Checked before the request is queued, so a stop that arrived while the
    // channel opened sends nothing.
    if controls.stop.is_stopped() && !controls.hooks.removes(Mutant::IgnoreStopInSetup) {
        return Err(Failure::Cancelled);
    }
    controls.hooks.record(Event::ExecSent);
    // No PTY and no environment (`ssh -T`). The reply arrives on the
    // channel, where the pump reads it.
    if channel.exec(true, command.as_bytes()).await.is_err() {
        return Err(session_error(session).await.unwrap_or(Failure::Unreachable));
    }
    Ok(channel)
}

/// russh's handle, and whether the session task's end has been observed
/// through it. The handle's join is a oneshot receiver that panics when
/// polled again after it completed, and both the failure classification and
/// the teardown wait for the end, so every wait goes through
/// [`Session::wait_end`], which polls it at most until it completes.
pub(crate) struct Session {
    pub(crate) handle: Handle<Client>,
    ended: bool,
    hooks: Hooks,
}

impl Session {
    fn new(handle: Handle<Client>, hooks: &Hooks) -> Self {
        Self {
            handle,
            ended: false,
            hooks: hooks.clone(),
        }
    }

    /// Resolves when the session task has ended: with its result the first
    /// time, and at once with `Ok` after that (the result was taken).
    /// Cancelling it before the end leaves the join unpolled to completion.
    pub(crate) async fn wait_end(&mut self) -> Result<(), russh::Error> {
        if self.ended {
            return Ok(());
        }
        let result = (&mut self.handle).await;
        // Set in the same poll that completed the join, so no cancellation
        // can fall between the two.
        self.ended = true;
        self.hooks.record(Event::SessionEnded);
        result
    }
}

/// The failure the session ended with, once it has ended with one.
pub(crate) async fn session_error(session: &mut Session) -> Option<Failure> {
    if !session.handle.is_closed() {
        return None;
    }
    match timeout(SESSION_END_WAIT, session.wait_end()).await {
        Ok(Err(error)) => Some(classify(&error, None, true)),
        Ok(Ok(())) | Err(_) => None,
    }
}

/// Aborts a helper task when the tunnel's own task ends or is aborted.
pub(crate) struct AbortOnDrop(pub(crate) JoinHandle<()>);

impl AbortOnDrop {
    /// Aborts the task and waits until it has ended and dropped what it held.
    pub(crate) async fn end(mut self) {
        self.0.abort();
        let _ = (&mut self.0).await;
    }
}

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn pump(
    controls: &Controls,
    started: &mut Started,
    channel: Channel<Msg>,
    local_read: OwnedReadHalf,
    local_write: &mut OwnedWriteHalf,
) -> TunnelExit {
    let (mut remote, remote_write) = channel.split();
    let held = controls.hooks.holder(Holder::Forwarder);
    started.helpers.push(AbortOnDrop(tokio::spawn(async move {
        let _held = held;
        forward_input(local_read, remote_write).await;
    })));
    let stop = &controls.stop;
    let mut output = Output::default();
    loop {
        let message = tokio::select! {
            biased;
            () = stop.stopped() => return TunnelExit::Ssh(Failure::Cancelled),
            message = remote.wait() => message,
        };
        let Some(message) = message else { break };
        if controls.hooks.pump_panics() {
            panic!("test fault point: the pump panics");
        }
        if let ChannelMsg::Data { data } = message {
            // A caller that stopped reading must not hold the stop.
            let written = tokio::select! {
                biased;
                () = stop.stopped() => return TunnelExit::Ssh(Failure::Cancelled),
                written = local_write.write_all(&data) => written,
            };
            if written.is_err() {
                // The caller closed its end, so nobody reads the rest.
                return TunnelExit::Ssh(Failure::Cancelled);
            }
            continue;
        }
        match output.receive(message) {
            // EOF may precede exit-status and stderr. Keep the caller's
            // stream open until run records the typed exit, otherwise its
            // worker can observe EOF before the failure classification.
            Step::Continue | Step::Eof => {}
            Step::Refused => return TunnelExit::Ssh(Failure::Protocol),
            Step::Closed => break,
        }
    }
    match output.finish() {
        Some(exit) => exit,
        None => {
            let failure = match started.last_mut().and_then(|leg| leg.session.as_mut()) {
                Some(session) => session_error(session).await,
                None => None,
            };
            TunnelExit::Ssh(failure.unwrap_or(Failure::Unreachable))
        }
    }
}

/// Copies the caller's writes to the command's standard input. The caller's
/// end of input reaches the command as EOF.
async fn forward_input(mut local: OwnedReadHalf, remote: ChannelWriteHalf<Msg>) {
    let mut writer = remote.make_writer();
    if tokio::io::copy(&mut local, &mut writer).await.is_ok() {
        // An error means the channel is gone, which the pump reports.
        let _ = writer.shutdown().await;
    }
}

/// What the channel said besides standard output.
#[derive(Debug, Default)]
pub(crate) struct Output {
    /// The host accepted the exec request.
    accepted: bool,
    closed: bool,
    exit_status: Option<u32>,
    /// The command was killed by a signal; its name and message are not kept.
    signalled: bool,
    stderr: Tail,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Step {
    Continue,
    /// The command closed its standard output.
    Eof,
    /// The host refused to run the command.
    Refused,
    Closed,
}

impl Output {
    pub(crate) fn receive(&mut self, message: ChannelMsg) -> Step {
        match message {
            ChannelMsg::ExtendedData { data, ext: STDERR } => self.stderr.push(&data),
            ChannelMsg::Eof => return Step::Eof,
            ChannelMsg::ExitStatus { exit_status } => self.exit_status = Some(exit_status),
            ChannelMsg::ExitSignal { .. } => self.signalled = true,
            ChannelMsg::Success => self.accepted = true,
            ChannelMsg::Failure if !self.accepted => return Step::Refused,
            ChannelMsg::Close => {
                self.closed = true;
                return Step::Closed;
            }
            _ => {}
        }
        Step::Continue
    }

    /// How the command ended, once the channel says it did; `None` when the
    /// session went away first, which is an SSH failure.
    pub(crate) fn finish(self) -> Option<TunnelExit> {
        (self.closed || self.exit_status.is_some() || self.signalled).then(|| TunnelExit::Remote {
            exit_status: self.exit_status,
            stderr_tail: self.stderr.into_vec(),
        })
    }
}

/// The last [`STDERR_TAIL`] bytes written to it.
#[derive(Debug, Default)]
pub(crate) struct Tail(VecDeque<u8>);

impl Tail {
    pub(crate) fn push(&mut self, data: &[u8]) {
        let data = data
            .get(data.len().saturating_sub(STDERR_TAIL)..)
            .unwrap_or(data);
        let overflow = (self.0.len() + data.len()).saturating_sub(STDERR_TAIL);
        self.0.drain(..overflow);
        self.0.extend(data);
    }

    pub(crate) fn into_vec(self) -> Vec<u8> {
        self.0.into()
    }
}

#[cfg(test)]
mod tests;
