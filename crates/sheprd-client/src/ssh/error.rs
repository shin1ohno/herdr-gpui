//! Why reaching a host over SSH failed.

use super::SshFailure;
use std::io;

// The route variants hold `herdr-ssh` types, which this crate builds only on
// iPadOS and in its Unix tests (`routes`).

#[derive(Debug, thiserror::Error)]
pub enum Error {
    // keep-sorted start
    #[error("SSH connection cancelled")]
    Cancelled,
    #[error("SSH bridge closed; check host trust, authentication, and remote Herdr installation")]
    Closed,
    /// The iPadOS in-process client could not start.
    #[cfg(target_os = "ios")]
    #[error(transparent)]
    InProcess(#[from] super::in_process::Error),
    /// A remote socket name other than the app's own lowercase words.
    #[error("invalid name for a socket on the host")]
    InvalidSocket,
    #[error("invalid SSH target (options, controls, and passwords are forbidden)")]
    InvalidTarget,
    /// The route failed at jump `leg`, 0 being the jump this device connects
    /// to, for the reason `herdr-ssh` classified (C2.9).
    #[cfg(any(target_os = "ios", all(test, unix)))]
    #[error("jump host {} of the route failed: {failure}", .leg.saturating_add(1))]
    Jump {
        leg: usize,
        failure: herdr_ssh::JumpFailure,
    },
    /// `jump_line` made no line for the set of hosts.
    #[cfg(any(target_os = "ios", all(test, unix)))]
    #[error(transparent)]
    JumpLine(herdr_ssh::JumpLineError),
    /// `ssh -G` named no user known hosts file a host key could be saved to.
    #[error("SSH has no user known hosts file to save the host key to")]
    KnownHostsUnavailable,
    #[error("SSH startup output exceeds limit")]
    OutputLimit,
    /// `ssh` closed the bridge before it was ready, for the reason classified.
    #[error("SSH bridge closed: {0}")]
    Refused(#[source] SshFailure),
    /// Jump `leg` and the destination share a pinned key (F-5), so a jump
    /// could pose as the destination; nothing was connected.
    #[cfg(any(target_os = "ios", all(test, unix)))]
    #[error("jump host {} of the route and the host share a trusted key", .leg.saturating_add(1))]
    RouteKeyShared { leg: usize },
    /// A route table is published and does not list the target.
    #[cfg(any(target_os = "ios", all(test, unix)))]
    #[error("the host is not among the saved hosts' routes")]
    RouteUnknown,
    #[error("SSH discovery timed out")]
    Timeout,
    #[error("SSH port forwarding is not supported on this platform")]
    Unsupported,
    // keep-sorted end
}

impl Error {
    /// The transport retry/cancellation category `crate::Error::kind` reports.
    pub(crate) fn kind(&self) -> io::ErrorKind {
        match self {
            Self::InvalidTarget | Self::InvalidSocket => io::ErrorKind::InvalidInput,
            Self::Unsupported => io::ErrorKind::Unsupported,
            Self::Cancelled => io::ErrorKind::Interrupted,
            Self::Closed => io::ErrorKind::UnexpectedEof,
            #[cfg(target_os = "ios")]
            Self::InProcess(error) => error.kind(),
            Self::Refused(failure) => refused_kind(*failure),
            // As `Refused` with the class the jump's failure reads as.
            #[cfg(any(target_os = "ios", all(test, unix)))]
            Self::Jump { failure, .. } => refused_kind(super::ipad::jump_failure(*failure)),
            #[cfg(any(target_os = "ios", all(test, unix)))]
            Self::JumpLine(_) => io::ErrorKind::InvalidInput,
            #[cfg(any(target_os = "ios", all(test, unix)))]
            Self::RouteKeyShared { .. } | Self::RouteUnknown => io::ErrorKind::PermissionDenied,
            Self::Timeout => io::ErrorKind::TimedOut,
            Self::KnownHostsUnavailable | Self::OutputLimit => io::ErrorKind::InvalidData,
        }
    }
}

fn refused_kind(failure: SshFailure) -> io::ErrorKind {
    match failure {
        SshFailure::HostKey | SshFailure::Auth => io::ErrorKind::PermissionDenied,
        SshFailure::Unreachable | SshFailure::NoRoute | SshFailure::LocalNetworkDenied => {
            io::ErrorKind::NotConnected
        }
        SshFailure::HerdrMissing => io::ErrorKind::NotFound,
        SshFailure::Other => io::ErrorKind::UnexpectedEof,
    }
}
