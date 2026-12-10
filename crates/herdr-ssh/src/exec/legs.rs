//! A route's legs (C2.2): each leg's transport, its key exchange checked
//! against that leg's pins, and its authentication as that leg's own user,
//! in order from the first jump to the destination; and which leg a failure
//! belongs to (C2.3).
//!
//! Leg 0 runs over TCP. Leg i runs over a `direct-tcpip` channel that
//! session i-1 opens to leg i's `Target.host` and port, the literal the
//! jump's `permitopen` names. A jump opens that one channel and nothing
//! else. Its pin check comes before any user name or signature, so a jump
//! that connects the channel elsewhere learns nothing it could replay: each
//! signature covers its own leg's session identifier.

use std::{sync::Arc, time::Duration};

use russh::{
    ChannelOpenFailure, ChannelStream,
    client::{self, Msg},
    keys::Algorithm,
};
use tokio::{
    net::TcpStream,
    time::{Instant, sleep, sleep_until, timeout},
};

use super::{
    Controls, LegStarted, Login, SESSION_END_WAIT, Session, Started, authenticate, close,
    session_error,
};
use crate::{
    ClientKey, Error, Failure, HostKey, JumpFailure, Leg, Scan, Target, TunnelExit,
    classify::classify,
    config,
    handler::{self, Client, Offered, OfferedSlot},
    hooks::{Holder, Mutant},
    teardown::{SignTracker, StopSignal},
    transport::{KillSwitch, Killable, LegStream},
};

/// The originator a `direct-tcpip` channel names: the real one is not the
/// jump's business.
const ORIGINATOR: (&str, u32) = ("127.0.0.1", 0);
/// How often attribution looks at the lower legs while it waits for one of
/// them to end.
const ATTRIBUTION_POLL: Duration = Duration::from_millis(10);

/// Where a connection ended, before it becomes an exit or an error: at a
/// jump, or at the destination (a caller's stop included).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ended {
    Jump { leg: usize, failure: JumpFailure },
    Destination(Failure),
}

impl Ended {
    pub(crate) fn exit(self) -> TunnelExit {
        match self {
            Self::Jump { leg, failure } => TunnelExit::Jump { leg, failure },
            Self::Destination(failure) => TunnelExit::Ssh(failure),
        }
    }

    /// The leg this end was seen at; the destination is leg `jumps`.
    fn leg(self, jumps: usize) -> usize {
        match self {
            Self::Jump { leg, .. } => leg,
            Self::Destination(_) => jumps,
        }
    }

    /// Whether a lower leg's end may be what this leg saw: the stream it
    /// runs over ended or stalled. A refused key or channel is the answer
    /// of a leg that is still there.
    fn may_follow_a_lower_end(self) -> bool {
        let failure = match self {
            Self::Destination(failure)
            | Self::Jump {
                failure: JumpFailure::Session(failure),
                ..
            } => failure,
            Self::Jump {
                failure: JumpFailure::ChannelTimeout,
                ..
            } => return true,
            Self::Jump { .. } => return false,
        };
        matches!(
            failure,
            Failure::Unreachable | Failure::Timeout | Failure::Protocol
        )
    }
}

impl From<Ended> for Error {
    fn from(ended: Ended) -> Self {
        match ended {
            Ended::Jump { leg, failure } => Self::Jump { leg, failure },
            Ended::Destination(failure) => Self::Failure(failure),
        }
    }
}

/// A failure of leg `index`'s own session.
fn own_failure(index: usize, jumps: usize, failure: Failure) -> Ended {
    if index < jumps && failure != Failure::Cancelled {
        Ended::Jump {
            leg: index,
            failure: JumpFailure::Session(failure),
        }
    } else {
        Ended::Destination(failure)
    }
}

/// Connects every leg of `login`'s route in order and authenticates at
/// each: per leg, its transport and key exchange within the connect
/// deadline, its authentication within the setup deadline that follows. On
/// success every session is in `started` and the destination's setup
/// deadline is returned, so what the caller opens next shares it. Every
/// failure leaves in `started` what the teardown must end; it is reported
/// where it was seen, for [`attribute`] to move to a lower leg.
pub(crate) async fn connect(
    login: &Login,
    controls: &Controls,
    signers: &SignTracker,
    started: &mut Started,
) -> Result<Instant, Ended> {
    let jumps = login.jumps.len();
    verifiable(login.legs(), jumps)?;
    for (index, leg) in login.jumps.iter().enumerate() {
        connect_leg(index, leg, jumps, &login.key, controls, signers, started).await?;
    }
    connect_leg(
        jumps,
        &login.destination,
        jumps,
        &login.key,
        controls,
        signers,
        started,
    )
    .await
}

/// Refuses a route before anything is connected when one of `legs` pins
/// only key types this client cannot verify: no key its host could offer
/// would match, so the jumps before it would learn a user name and a
/// signature for nothing (F1 review N2). The lowest such leg is reported.
fn verifiable<'a>(legs: impl Iterator<Item = &'a Leg>, jumps: usize) -> Result<(), Ended> {
    for (index, leg) in legs.enumerate() {
        if config::pinned_host_keys(leg.pins()).is_empty() {
            return Err(own_failure(index, jumps, Failure::HostKeyChanged));
        }
    }
    Ok(())
}

async fn connect_leg(
    index: usize,
    leg: &Leg,
    jumps: usize,
    key: &ClientKey,
    controls: &Controls,
    signers: &SignTracker,
    started: &mut Started,
) -> Result<Instant, Ended> {
    let own = move |failure: Failure| own_failure(index, jumps, failure);
    let host_keys = config::pinned_host_keys(leg.pins());
    if host_keys.is_empty() {
        // Every pin has a type this client cannot verify, so no key the host
        // could offer would match one.
        return Err(own(Failure::HostKeyChanged));
    }
    let connect_by = Instant::now() + controls.deadlines.connect;
    let stream = match index.checked_sub(1) {
        None => LegStream::Tcp(
            tcp(leg.target(), &controls.stop, connect_by)
                .await
                .map_err(own)?,
        ),
        Some(previous) => LegStream::Channel(
            channel_to(previous, leg.target(), started, controls, connect_by).await?,
        ),
    };
    started.legs.push(LegStarted::default());
    let Some(this) = started.legs.last_mut() else {
        return Err(own(Failure::Protocol));
    };
    handshake(stream, leg, host_keys, controls, this, connect_by)
        .await
        .map_err(own)?;
    let Some(session) = this.session.as_mut() else {
        // `handshake` keeps the session whenever it succeeds.
        return Err(own(Failure::Protocol));
    };
    let own_tracker;
    let signers = if index < jumps && controls.hooks.removes(Mutant::SignerPerLeg) {
        own_tracker = SignTracker::default();
        &own_tracker
    } else {
        signers
    };
    // From here the session task is joined through the handle, so the
    // setup future may be dropped on a stop or its deadline.
    let setup_by = Instant::now() + controls.deadlines.setup;
    let observe_stop = !controls.hooks.removes(Mutant::IgnoreStopInSetup);
    let authenticated = tokio::select! {
        biased;
        () = controls.stop.stopped(), if observe_stop => Err(Failure::Cancelled),
        () = sleep_until(setup_by) => Err(Failure::Timeout),
        authenticated = authenticate(session, &leg.target().user, key, controls, signers) => {
            authenticated
        }
    };
    authenticated.map_err(own)?;
    Ok(setup_by)
}

/// TCP to the route's first leg, by `connect_by`.
async fn tcp(
    target: &Target,
    stop: &StopSignal,
    connect_by: Instant,
) -> Result<TcpStream, Failure> {
    // Until the TCP connection exists nothing of SSH has started, so this
    // future may be dropped.
    let address = (target.host.as_str(), target.port);
    let socket = tokio::select! {
        biased;
        () = stop.stopped() => return Err(Failure::Cancelled),
        () = sleep_until(connect_by) => return Err(Failure::Timeout),
        socket = TcpStream::connect(address) => {
            socket.map_err(|error| classify(&russh::Error::IO(error), None, true))?
        }
    };
    // As russh's own `connect` does with `Config::nodelay`; a failure only
    // costs latency.
    let _ = socket.set_nodelay(true);
    Ok(socket)
}

/// A `direct-tcpip` channel from leg `previous`'s session to `next`, by
/// `connect_by` (the next leg's connect deadline). The jump's refusal is
/// typed from russh's reason, never from its text.
async fn channel_to(
    previous: usize,
    next: &Target,
    started: &mut Started,
    controls: &Controls,
    connect_by: Instant,
) -> Result<ChannelStream<Msg>, Ended> {
    let jump = |failure| Ended::Jump {
        leg: previous,
        failure,
    };
    let Some(session) = started
        .legs
        .get_mut(previous)
        .and_then(|leg| leg.session.as_mut())
    else {
        return Err(jump(JumpFailure::Session(Failure::Protocol)));
    };
    let opening = session.handle.channel_open_direct_tcpip(
        next.host.as_str(),
        u32::from(next.port),
        ORIGINATOR.0,
        ORIGINATOR.1,
    );
    let opened = tokio::select! {
        biased;
        () = controls.stop.stopped() => return Err(Ended::Destination(Failure::Cancelled)),
        () = sleep_until(connect_by) => return Err(jump(JumpFailure::ChannelTimeout)),
        opened = opening => opened,
    };
    match opened {
        Ok(channel) => Ok(channel.into_stream()),
        Err(russh::Error::ChannelOpenFailure(reason)) => Err(jump(match reason {
            ChannelOpenFailure::AdministrativelyProhibited => JumpFailure::Prohibited,
            ChannelOpenFailure::ConnectFailed => JumpFailure::NextUnreachable,
            ChannelOpenFailure::UnknownChannelType
            | ChannelOpenFailure::ResourceShortage
            | ChannelOpenFailure::Other { .. } => JumpFailure::ChannelRefused,
        })),
        Err(error) => {
            let failure = session_error(session)
                .await
                .unwrap_or_else(|| classify(&error, None, true));
            Err(jump(JumpFailure::Session(failure)))
        }
    }
}

/// The key exchange over `stream`, accepting only a key in `leg`'s pins, by
/// `connect_by`. On success the session is in `this`; on a stop or the
/// deadline the stream is cut and the handshake driven to its end, so no
/// session task is left that nothing can join.
async fn handshake(
    stream: LegStream,
    leg: &Leg,
    host_keys: Vec<Algorithm>,
    controls: &Controls,
    this: &mut LegStarted,
    connect_by: Instant,
) -> Result<(), Failure> {
    let stop = &controls.stop;
    let transport = Arc::new(KillSwitch::new(controls.hooks.deaf_transport()));
    this.transport = Some(Arc::clone(&transport));
    let offered = OfferedSlot::default();
    let client = Client::new(leg.pins().to_vec(), true, Arc::clone(&offered))
        .holding(controls.hooks.holder(Holder::Handler))
        .accepting_any(controls.hooks.removes(Mutant::AcceptAnyHostKey));
    let stream = Killable::new(stream, Arc::clone(&transport));
    let connecting = client::connect_stream(config::config(host_keys), stream, client);
    tokio::pin!(connecting);
    let connected = tokio::select! {
        biased;
        () = stop.stopped() => Err(Failure::Cancelled),
        () = sleep_until(connect_by) => Err(Failure::Timeout),
        connected = &mut connecting => Ok(connected),
    };
    let connected = match connected {
        Ok(connected) => connected,
        Err(cut) => {
            if controls.hooks.removes(Mutant::DropConnectingOnCut) {
                // The mutant drops the handshake, leaving any session task
                // russh spawned to run on with the stream.
                return Err(cut);
            }
            // russh may already run the session task, which only this future
            // can join, so it is driven to its end rather than dropped:
            // cutting the stream fails the handshake at once.
            transport.kill();
            match timeout(controls.deadlines.join, &mut connecting).await {
                // It finished meanwhile; the teardown disconnects and joins.
                Ok(Ok(handle)) => this.session = Some(Session::new(handle, &controls.hooks)),
                Ok(Err(_)) => {}
                Err(_) => this.unjoined = true,
            }
            return Err(cut);
        }
    };
    match connected {
        Ok(handle) => {
            this.session = Some(Session::new(handle, &controls.hooks));
            Ok(())
        }
        Err(error) => Err(classify(&error, handler::take(&offered).as_ref(), true)),
    }
}

/// The end to report for `ended` (C2.3): the lowest leg below the one it was
/// seen at whose session has ended, or `ended` itself. A lower leg's end
/// ends every leg above it, so when the seen failure may follow one, this
/// waits up to [`SESSION_END_WAIT`] for a lower leg to report.
pub(crate) async fn attribute(started: &mut Started, ended: Ended, jumps: usize) -> Ended {
    if ended == Ended::Destination(Failure::Cancelled) {
        return ended;
    }
    let seen = ended.leg(jumps);
    let patience = if ended.may_follow_a_lower_end() {
        SESSION_END_WAIT
    } else {
        Duration::ZERO
    };
    let until = Instant::now() + patience;
    loop {
        for (index, leg) in started.legs.iter_mut().take(seen).enumerate() {
            let Some(session) = leg.session.as_mut() else {
                continue;
            };
            if session.handle.is_closed() {
                let failure = session_error(session).await.unwrap_or(Failure::Unreachable);
                return Ended::Jump {
                    leg: index,
                    failure: JumpFailure::Session(failure),
                };
            }
        }
        if Instant::now() >= until {
            return ended;
        }
        sleep(ATTRIBUTION_POLL).await;
    }
}

/// Connects `jumps` and scans `target`'s key over a channel of the last
/// one, without authenticating at `target`, so it never learns a user name.
/// The jumps' sessions are ended before this returns: a scan gives no
/// receipt, but leaves nothing running.
pub(crate) async fn scan(
    jumps: &[Leg],
    key: &ClientKey,
    target: &Target,
    pins: Vec<HostKey>,
    controls: &Controls,
) -> Result<Scan, Ended> {
    let signers = SignTracker::default();
    let mut started = Started::default();
    let scanned = scan_through(jumps, key, target, pins, controls, &signers, &mut started).await;
    let scanned = match scanned {
        Ok(scan) => Ok(scan),
        Err(ended) => Err(attribute(&mut started, ended, jumps.len()).await),
    };
    let _ = close::end_work(started, &signers, controls).await;
    scanned
}

async fn scan_through(
    jumps: &[Leg],
    key: &ClientKey,
    target: &Target,
    pins: Vec<HostKey>,
    controls: &Controls,
    signers: &SignTracker,
    started: &mut Started,
) -> Result<Scan, Ended> {
    let count = jumps.len();
    verifiable(jumps.iter(), count)?;
    for (index, leg) in jumps.iter().enumerate() {
        connect_leg(index, leg, count, key, controls, signers, started).await?;
    }
    let Some(last) = count.checked_sub(1) else {
        return Err(Ended::Destination(Failure::Protocol));
    };
    let connect_by = Instant::now() + controls.deadlines.connect;
    let stream = channel_to(last, target, started, controls, connect_by).await?;
    // The destination's leg, so the teardown ends its handshake after the
    // jumps' sessions are joined, as for any other leg.
    started.legs.push(LegStarted::default());
    let Some(this) = started.legs.last_mut() else {
        return Err(Ended::Destination(Failure::Protocol));
    };
    scan_over(LegStream::Channel(stream), pins, controls, this, connect_by)
        .await
        .map_err(Ended::Destination)
}

/// The scan's key exchange over `stream`: the handler records the offered
/// key and refuses every key, so the connection ends before
/// authentication. A stop or the deadline cuts the stream and drives the
/// handshake to its end, as [`handshake`] does.
async fn scan_over(
    stream: LegStream,
    pins: Vec<HostKey>,
    controls: &Controls,
    this: &mut LegStarted,
    connect_by: Instant,
) -> Result<Scan, Failure> {
    let pinned = !pins.is_empty();
    let offered = OfferedSlot::default();
    let host_keys = config::scan_host_keys(&pins);
    let transport = Arc::new(KillSwitch::new(controls.hooks.deaf_transport()));
    this.transport = Some(Arc::clone(&transport));
    let client = Client::new(pins, false, Arc::clone(&offered));
    let stream = Killable::new(stream, Arc::clone(&transport));
    let connecting = client::connect_stream(config::config(host_keys), stream, client);
    tokio::pin!(connecting);
    let outcome = tokio::select! {
        biased;
        () = controls.stop.stopped() => Err(Failure::Cancelled),
        () = sleep_until(connect_by) => Err(Failure::Timeout),
        outcome = &mut connecting => Ok(outcome),
    };
    let outcome = match outcome {
        Ok(outcome) => Some(outcome),
        Err(cut) => {
            transport.kill();
            match timeout(controls.deadlines.join, &mut connecting).await {
                // Unreachable while the check refuses every key; the
                // teardown joins it.
                Ok(Ok(handle)) => this.session = Some(Session::new(handle, &controls.hooks)),
                Ok(Err(_)) => {}
                Err(_) => this.unjoined = true,
            }
            if cut == Failure::Cancelled {
                return Err(cut);
            }
            None
        }
    };
    match handler::take(&offered) {
        Some(Offered::Pinned) => return Ok(Scan::Trusted),
        Some(Offered::New(key)) => return Ok(Scan::New(vec![key])),
        Some(Offered::Changed(key)) => return Ok(Scan::Changed { offered: key }),
        Some(Offered::Refused) => return Err(Failure::HostKeyChanged),
        None => {}
    }
    Err(match outcome {
        None => Failure::Timeout,
        Some(Err(error)) => classify(&error, None, pinned),
        // Unreachable while the check refuses every key; the teardown
        // joins it.
        Some(Ok(handle)) => {
            this.session = Some(Session::new(handle, &controls.hooks));
            Failure::Protocol
        }
    })
}
