use thiserror::Error;

/// Why an SSH connection failed, classified from russh's typed results and
/// never from text the server sent. `sheprd-client` maps each class onto its
/// own `SshFailure`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum Failure {
    // keep-sorted start
    /// The client key was refused, including partial success.
    #[error("the host refused this device's key")]
    Auth,
    /// The caller asked to stop.
    #[error("cancelled")]
    Cancelled,
    /// A key is pinned for the host and the offered key matches none of the
    /// pinned keys, whatever its type; also no common host key algorithm with
    /// the pinned types, a bad server signature, or a host certificate.
    #[error("the host key changed")]
    HostKeyChanged,
    /// The host offered a key and no key is pinned for it.
    #[error("the host key is not trusted yet")]
    HostKeyUnknown,
    /// The peer broke the protocol or offered nothing in the allow-list.
    #[error("the SSH connection failed")]
    Protocol,
    /// Connect, key exchange, or keepalive ran past its deadline.
    #[error("the host did not answer in time")]
    Timeout,
    /// Name resolution, TCP connect, or the connection dropped.
    #[error("the host is unreachable")]
    Unreachable,
    // keep-sorted end
}

/// Why a route failed at one of its jumps (C2.3); the jump's index is kept
/// beside it. Like [`Failure`], each class comes from russh's typed results,
/// never from text the jump host sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum JumpFailure {
    // keep-sorted start
    /// The jump refused the channel to the next host for a reason other
    /// than the two below: an unknown channel type, a resource shortage, or
    /// a reason code outside RFC 4254.
    #[error("the jump host refused the connection to the next host")]
    ChannelRefused,
    /// The jump did not answer the channel request within the next leg's
    /// connect deadline.
    #[error("the jump host did not open the connection to the next host in time")]
    ChannelTimeout,
    /// The jump accepted the channel request but could not connect to the
    /// next host (`SSH_OPEN_CONNECT_FAILED`).
    #[error("the jump host could not reach the next host")]
    NextUnreachable,
    /// The jump does not allow this key to open a channel to the next host
    /// (`SSH_OPEN_ADMINISTRATIVELY_PROHIBITED`): a `restrict` line, a
    /// `permitopen` that does not list it, or `AllowTcpForwarding no`.
    #[error("the jump host does not allow forwarding to the next host")]
    Prohibited,
    /// The jump's own session failed: it was unreachable, its key is not
    /// pinned or changed, it refused this device's key, or it went away.
    #[error(transparent)]
    Session(Failure),
    // keep-sorted end
}

/// Errors from this crate's API. Connection failures are [`Failure`]s;
/// the other variants are local.
#[derive(Debug, Error)]
pub enum Error {
    // keep-sorted start
    #[error(transparent)]
    Failure(#[from] Failure),
    #[error(transparent)]
    Forward(#[from] crate::forward::Error),
    /// A host key alias outside the host-name grammar ([`crate::PinName::alias`]).
    #[error("invalid host key alias: {reason}")]
    InvalidAlias { reason: &'static str },
    /// A client public key that is not an uncompressed P-256 point.
    #[error("invalid device key: {reason}")]
    InvalidClientKey { reason: &'static str },
    /// A route with no jump or more than [`crate::MAX_JUMPS`], or one that
    /// names a host and port twice, its destination included.
    #[error("invalid SSH route: {reason}")]
    InvalidRoute { reason: &'static str },
    /// A target that is not `user@host[:port]` as docs/ios.md defines it.
    #[error("invalid SSH target: {reason}")]
    InvalidTarget { reason: &'static str },
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// The route failed at jump `leg` (0 is the jump this device connects
    /// to) before its destination was reached.
    #[error("jump host {} of the route failed: {failure}", .leg + 1)]
    Jump { leg: usize, failure: JumpFailure },
    /// The `known_hosts` file could not be read, parsed, or written.
    #[error("known hosts file {operation}")]
    KnownHosts {
        operation: &'static str,
        #[source]
        source: std::io::Error,
    },
    /// The host's pins changed between the review and its confirmation.
    #[error("the host's trusted keys changed before confirmation")]
    PinnedMeanwhile,
    // keep-sorted end
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
