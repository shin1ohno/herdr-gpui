//! The line a jump host's `authorized_keys` needs for this device's key
//! (C2.6): `restrict` with port forwarding turned back on, and a
//! `permitopen` for each next hop the jump must reach. The line is hygiene,
//! not a boundary: anyone who can make this key sign can reach the listed
//! hosts through the jump; the boundary is the jump host's account.

use std::collections::BTreeSet;

use thiserror::Error;

use crate::{
    ClientKey, Target,
    hooks::{Hooks, Mutant},
};

/// The longest jump line, in bytes without the newline: OpenSSH reads
/// `authorized_keys` lines of up to 8 kilobytes.
pub const JUMP_LINE_LIMIT: usize = 8191;

/// One `permitopen` value: a leg's host and port exactly as this client
/// sends them in its `direct-tcpip` request (`host:port`, IPv6 as
/// `[addr]:port`). sshd compares the literal; it does no name lookup.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PermitOpen(String);

impl PermitOpen {
    /// The value for a `direct-tcpip` channel to `target`. A parsed target's
    /// host is already in the grammar sshd's option parser accepts; anything
    /// else, from a `Target` built field by field, becomes `-`, so the value
    /// can neither end its quotes nor break the line.
    pub fn to(target: &Target) -> Self {
        let host: String = target
            .host
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':') {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        if host.contains(':') {
            Self(format!("[{host}]:{}", target.port))
        } else {
            Self(format!("{host}:{}", target.port))
        }
    }

    /// `localhost:*`: every port on the jump's own loopback.
    pub fn localhost_any() -> Self {
        Self("localhost:*".to_owned())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A non-empty, sorted set of [`PermitOpen`], so the same set always gives
/// a byte-identical line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermitSet(BTreeSet<PermitOpen>);

impl PermitSet {
    /// `None` when `set` is empty: a line without `permitopen` would let the
    /// key forward anywhere.
    pub fn new(set: BTreeSet<PermitOpen>) -> Option<Self> {
        (!set.is_empty()).then_some(Self(set))
    }

    /// This set and [`PermitOpen::localhost_any`].
    pub fn with_localhost_any(&self) -> Self {
        let mut set = self.0.clone();
        set.insert(PermitOpen::localhost_any());
        Self(set)
    }

    pub fn iter(&self) -> impl Iterator<Item = &PermitOpen> {
        self.0.iter()
    }
}

/// Why [`ClientKey::jump_line`] made no line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum JumpLineError {
    /// The line would be longer than [`JUMP_LINE_LIMIT`].
    #[error("the jump host line would be {bytes} bytes long; the limit is 8191")]
    TooLong { bytes: usize },
}

impl ClientKey {
    /// The jump host's `authorized_keys` line for this key:
    /// `restrict,port-forwarding,permitopen="<n1>",… ecdsa-sha2-nistp256
    /// AAAA… <comment>`. The key fields and the comment are those of
    /// [`ClientKey::authorized_keys_line`], so the comment is visible ASCII
    /// and the result is exactly one line. `permitlisten` is never added.
    pub fn jump_line(&self, comment: &str, permits: &PermitSet) -> Result<String, JumpLineError> {
        self.jump_line_with(comment, permits, &Hooks::default())
    }

    /// [`ClientKey::jump_line`] with its test hooks.
    pub(crate) fn jump_line_with(
        &self,
        comment: &str,
        permits: &PermitSet,
        hooks: &Hooks,
    ) -> Result<String, JumpLineError> {
        let mut line = String::from("restrict,port-forwarding");
        for permit in permits.iter() {
            line.push_str(",permitopen=\"");
            line.push_str(permit.as_str());
            line.push('"');
        }
        line.push(' ');
        line.push_str(&self.key_and_comment(comment));
        if line.len() > JUMP_LINE_LIMIT && !hooks.removes(Mutant::NoJumpLineLimit) {
            return Err(JumpLineError::TooLong { bytes: line.len() });
        }
        Ok(line)
    }
}

#[cfg(test)]
mod tests;
