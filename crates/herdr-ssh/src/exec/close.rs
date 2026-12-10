//! The end of a tunnel's local SSH work: every path through the tunnel,
//! a normal exit included, ends here, and only this decides between
//! `Complete` and `Unproven` (the conditions are in `crate::teardown`).

use std::sync::Arc;

use russh::Disconnect;
use tokio::time::{Instant, sleep, timeout, timeout_at};

use super::{Controls, LegStarted, Login, Session, Started};
use crate::{
    hooks::{Event, Mutant},
    teardown::{Outcome, SignTracker},
    transport::KillSwitch,
};

pub(crate) async fn close(
    started: Started,
    login: Login,
    signers: &SignTracker,
    controls: &Controls,
) -> Outcome {
    let hooks = &controls.hooks;
    if let Some(delay) = hooks.teardown_delay() {
        sleep(delay).await;
    }
    if hooks.removes(Mutant::LogTarget) {
        for leg in login.legs() {
            tracing::debug!(
                category = "ssh",
                user = leg.target().user.as_str(),
                host = leg.target().host.as_str(),
                "ssh tunnel teardown started"
            );
        }
    }
    let outcome = end_work(started, signers, controls).await;
    let mut login = Some(login);
    if !hooks.removes(Mutant::KeepRequest) {
        // Condition 4, on every outcome: the tunnel's copies of the key and
        // the pins go now, not whenever the task's future is dropped.
        login = None;
    }
    hooks.record(match outcome {
        Outcome::Complete => Event::Receipt,
        Outcome::Unproven => Event::Unproven,
    });
    tracing::debug!(
        category = "ssh",
        outcome = outcome.as_str(),
        "ssh tunnel teardown"
    );
    drop(login);
    outcome
}

/// Ends what the tunnel started, in order: the helpers that hold a channel's
/// write half, the input forwarder or a forward's relays (condition 2), each
/// leg's session task from the destination outwards (condition 1, C2.5),
/// then running signing closures (condition 3). Every leg shares the one
/// deadline. On `Unproven` every transport is cut, so a session task that
/// could not be joined still ends soon.
pub(super) async fn end_work(
    mut started: Started,
    signers: &SignTracker,
    controls: &Controls,
) -> Outcome {
    let hooks = &controls.hooks;
    let deadlines = controls.deadlines;
    let by = Instant::now() + deadlines.join;
    let transports: Vec<Arc<KillSwitch>> = started
        .legs
        .iter()
        .filter_map(|leg| leg.transport.clone())
        .collect();
    let give_up = || {
        for transport in &transports {
            transport.kill();
        }
        Outcome::Unproven
    };
    // Each helper holds a channel's write half, and so a sender into the
    // destination's session task.
    if !hooks.removes(Mutant::KeepInputForwarder) {
        for helper in std::mem::take(&mut started.helpers) {
            if timeout_at(by, helper.end()).await.is_err() {
                return give_up();
            }
        }
    }
    if started.legs.iter().any(|leg| leg.unjoined) {
        return give_up();
    }
    let skip_join = hooks.removes(Mutant::ReceiptBeforeJoin);
    let accept_late = hooks.removes(Mutant::CompleteOnJoinTimeout);
    let destination = started.legs.len().saturating_sub(1);
    for (index, leg) in started.legs.iter_mut().enumerate().rev() {
        // The mutant drops a jump's session without joining it.
        let skip_leg = skip_join || (index < destination && hooks.removes(Mutant::SkipJumpJoin));
        // The mutant gives every leg the whole deadline.
        let leg_by = if hooks.removes(Mutant::DeadlinePerLeg) {
            Instant::now() + deadlines.join
        } else {
            by
        };
        if !end_leg(leg, skip_leg, accept_late, controls, leg_by).await {
            return give_up();
        }
        hooks.record(Event::LegEnded(index));
    }
    if !hooks.removes(Mutant::IgnoreSigners)
        && timeout(deadlines.signers, signers.idle()).await.is_err()
        && !hooks.removes(Mutant::CompleteOnSignerTimeout)
    {
        return give_up();
    }
    drop(started);
    Outcome::Complete
}

/// Ends one leg's session task by `by`: `false` when it may still run.
async fn end_leg(
    leg: &mut LegStarted,
    skip_join: bool,
    accept_late: bool,
    controls: &Controls,
    by: Instant,
) -> bool {
    let transport = leg.transport.clone();
    if let Some(session) = leg.session.take() {
        let joined = if skip_join {
            // The mutant drops the handle and does not wait for the task,
            // which ends on its own some time after the receipt.
            drop(session);
            true
        } else {
            join(session, transport.as_deref(), controls, by).await
        };
        if !joined && !accept_late {
            return false;
        }
    }
    // The session task owns the stream, so a stream not yet dropped means a
    // task that may still run. A task that ended a moment ago may still be
    // dropping it, so this waits within the same deadline.
    if !skip_join
        && !accept_late
        && let Some(transport) = &transport
        && timeout_at(by, transport.wait_released()).await.is_err()
    {
        return false;
    }
    true
}

/// Disconnects the session and waits, by `by`, for russh's session task to
/// end. A host that stops reading cannot hold this: the disconnect is queued
/// with a deadline, and after the grace the stream is cut. A session the host
/// or the network already ended, whose end the failure classification has
/// observed, counts as joined without polling the join again.
///
/// Cutting the stream is not always enough. While the task waits for the
/// signature it asked for (an authentication the stop interrupted), it reads
/// neither the stream nor its messages, and discards the disconnect; only
/// losing every sender ends that wait (russh 0.65 `client/encrypted.rs`).
/// So the handle goes too, and the end is shown by the drop of the stream
/// the task owns: the runtime has one thread, so when this task sees the
/// drop, the session task's future has finished.
async fn join(
    mut session: Session,
    transport: Option<&KillSwitch>,
    controls: &Controls,
    by: Instant,
) -> bool {
    if controls.hooks.removes(Mutant::PollJoinTwice) {
        // The mutant forgets that the join completed, so it is polled again.
        session.ended = false;
    }
    let grace = (Instant::now() + controls.deadlines.disconnect).min(by);
    let _ = timeout_at(
        grace,
        session.handle.disconnect(Disconnect::ByApplication, "", ""),
    )
    .await;
    let late = controls.hooks.join_delay();
    let joined = timeout_at(grace, async {
        if let Some(late) = late {
            sleep(late).await;
        }
        // The task's own result was already reported, or is not ours to report.
        let _ = session.wait_end().await;
    })
    .await
    .is_ok();
    if joined {
        return true;
    }
    let Some(transport) = transport else {
        return false;
    };
    transport.kill();
    drop(session);
    timeout_at(by, async {
        if let Some(late) = late {
            sleep(late).await;
        }
        transport.wait_released().await;
    })
    .await
    .is_ok()
}
