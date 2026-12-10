//! An SSH client that runs inside the process, for platforms that cannot start
//! `ssh` (iPadOS). It does what Herdr needs: run a command on a host over
//! an exec channel and expose that channel's standard streams as one end of a
//! `UnixStream::pair()`, so `sheprd-client` can read the remote bridge exactly
//! as it reads an `ssh` child's (docs/ios.md, "SSH transport"); and carry TCP
//! connections to a port on the host's loopback over `direct-tcpip` channels
//! of a dedicated connection with the same policy ([`forward`]). Each of them
//! can reach its host through up to [`MAX_JUMPS`] jump hosts, as `ssh -J`
//! ([`exec_via`], [`scan_via`], [`Forward::connect_via`]); host keys may be
//! pinned under a host key alias ([`PinName`]).
//!
//! russh does the protocol on one process-wide current-thread tokio runtime
//! that lives on its own thread; nothing async crosses this crate's API. The
//! client key is held outside the crate (the Secure Enclave on iPad) and
//! reached through a signing closure. Host keys are pinned in an OpenSSH
//! `known_hosts` file that this crate reads and writes itself, because a pin
//! of any key type must make every other key a changed key.
//!
//! A caller that must know a tunnel's local work has ended before it starts
//! another (a reader that must never run twice at once) stops the tunnel and
//! waits for its [`Teardown`]: a [`TeardownReceipt`] names the tunnel it
//! ends and is only given once russh's session task has been joined (module
//! `teardown` lists what it shows and what it does not).
//!
//! The crate builds on every Unix target, so its integration tests run on
//! macOS against a private `sshd` (`just test-ssh`).

#![cfg(unix)]

// keep-sorted start
mod classify;
mod client_key;
mod config;
mod error;
mod exec;
pub mod forward;
mod handler;
mod hooks;
mod host_key;
mod known_hosts;
mod permit;
mod pin_name;
mod route;
mod runtime;
mod target;
pub mod teardown;
#[cfg(test)]
mod test_host;
mod transport;
mod tunnel;
// keep-sorted end

pub use client_key::{ClientKey, SignError};
pub use error::{Error, Failure, JumpFailure, Result};
pub use forward::Forward;
pub use host_key::HostKey;
pub use known_hosts::{KnownHosts, Pins};
pub use permit::{JUMP_LINE_LIMIT, JumpLineError, PermitOpen, PermitSet};
pub use pin_name::PinName;
pub use route::{Leg, MAX_JUMPS, Route};
pub use target::Target;
pub use teardown::{Teardown, TeardownReceipt, TunnelId};
pub use tunnel::{Scan, Tunnel, TunnelExit, exec, exec_via, scan, scan_via};
