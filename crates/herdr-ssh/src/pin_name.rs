//! The name a host's keys are pinned under in `known_hosts` (C2.1): the
//! target's own name, or a host key alias the user chose for it, as
//! OpenSSH's `HostKeyAlias`. Only [`Target::pin_name`](crate::Target::pin_name)
//! and [`PinName::alias`] build one, so [`KnownHosts`](crate::KnownHosts)
//! never sees free text: a name is lower-case ASCII without `,`, `!`,
//! whitespace, a pattern character or a control character, and is written
//! to the file verbatim.

use crate::{Error, Result, target};

/// The name a host's keys are pinned under in `known_hosts`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PinName(String);

impl PinName {
    /// A host key alias in the target host-name grammar: letters, digits,
    /// `-` and `.` in labels of 1-63 bytes, at most 253 bytes, lower-cased
    /// and without one trailing dot. A dotted IPv4 address passes. IPv6,
    /// brackets, a port, whitespace, control characters, `,` `!` `*` `?`
    /// `|` `@` `#`, and the empty string are refused, so an alias names
    /// only a port-22-style pin.
    pub fn alias(text: &str) -> Result<Self> {
        if text.strip_suffix('.').unwrap_or(text).is_empty() {
            return Err(invalid("the alias is empty"));
        }
        if text.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(invalid(
                "the alias contains whitespace or control characters",
            ));
        }
        if text.contains(['[', ']', ':']) {
            return Err(invalid(
                "an alias is a host name, without brackets, a port, or an IPv6 address",
            ));
        }
        target::host_name(text).map(Self).map_err(invalid)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The target's own name, as [`crate::Target::pin_name`] builds it from a
    /// parsed host and port.
    pub(crate) fn of_target(name: String) -> Self {
        Self(name)
    }

    /// Whether the name can be written to `known_hosts` as one host field.
    /// Always true for a name from a parsed target or an alias; a `Target`
    /// built field by field may hold anything.
    pub(crate) fn is_writable(&self) -> bool {
        !self.0.is_empty()
            && self
                .0
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']'))
    }
}

fn invalid(reason: &'static str) -> Error {
    Error::InvalidAlias { reason }
}

#[cfg(test)]
mod tests;
