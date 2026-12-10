//! Routes through jump hosts, as `ssh -J a,b` (C2.2). A [`Route`] is the
//! jumps before the destination, first contacted first; each is a [`Leg`]
//! that already holds its pins, so no packet goes to a jump whose key is not
//! trusted. The connection itself is `exec`'s: leg 0 is TCP, and each later
//! leg runs over a `direct-tcpip` channel of the session before it,
//! authenticated as that leg's own user with the one device key.

use crate::{
    Error, Failure, HostKey, Pins, Result, Target,
    hooks::{Hooks, Mutant},
    tunnel,
};

/// The most jumps one route may have (four sessions with the destination).
pub const MAX_JUMPS: usize = 3;

/// One session of a route: its target and the keys its host may show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leg {
    target: Target,
    pins: Vec<HostKey>,
}

impl Leg {
    /// A leg to `target` whose host must show one of `pins`. With
    /// [`Pins::None`] or no key the error is [`Failure::HostKeyUnknown`] and
    /// nothing is connected: only an explicit scan and trust pin a host.
    pub fn pinned(target: Target, pins: &Pins) -> Result<Self> {
        Self::pinned_with(target, pins, &Hooks::default())
    }

    /// [`Leg::pinned`] with its test hooks.
    pub(crate) fn pinned_with(target: Target, pins: &Pins, hooks: &Hooks) -> Result<Self> {
        match pins {
            Pins::Keys(keys) if !keys.is_empty() => Ok(Self {
                target,
                pins: keys.clone(),
            }),
            Pins::Keys(_) | Pins::None => {
                if hooks.removes(Mutant::ConnectBeforePinCheck) {
                    tunnel::connect_anyway(&target);
                }
                Err(Failure::HostKeyUnknown.into())
            }
        }
    }

    pub fn target(&self) -> &Target {
        &self.target
    }

    pub(crate) fn pins(&self) -> &[HostKey] {
        &self.pins
    }
}

/// The jumps before the destination, first contacted first (`-J a,b`: a,
/// then b). Nothing is reused between connections: every tunnel, scan and
/// forward opens the whole route from leg 0.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Route {
    jumps: Vec<Leg>,
}

impl Route {
    /// No jump: the destination is reached over TCP.
    pub fn direct() -> Self {
        Self::default()
    }

    /// Through 1 to [`MAX_JUMPS`] jumps, each (host, port) once.
    pub fn through(jumps: Vec<Leg>) -> Result<Self> {
        if jumps.is_empty() {
            return Err(invalid("a route through jump hosts needs a jump"));
        }
        if jumps.len() > MAX_JUMPS {
            return Err(invalid("a route has at most 3 jump hosts"));
        }
        for (index, leg) in jumps.iter().enumerate() {
            if jumps
                .iter()
                .take(index)
                .any(|earlier| same_host(earlier.target(), leg.target()))
            {
                return Err(invalid("a route names one host and port twice"));
            }
        }
        Ok(Self { jumps })
    }

    pub fn jumps(&self) -> &[Leg] {
        &self.jumps
    }

    /// Refuses a destination whose (host, port) is one of the jumps'.
    pub(crate) fn check_destination(&self, target: &Target) -> Result<()> {
        if self
            .jumps
            .iter()
            .any(|jump| same_host(jump.target(), target))
        {
            return Err(invalid("the destination is also a jump host of its route"));
        }
        Ok(())
    }

    /// The target the first packet of a connection to `destination` goes
    /// to: the first jump, or the destination itself.
    pub(crate) fn first_hop<'a>(&'a self, destination: &'a Target) -> &'a Target {
        self.jumps.first().map_or(destination, Leg::target)
    }
}

/// Whether two targets name one (host, port); the users may differ.
fn same_host(a: &Target, b: &Target) -> bool {
    a.host == b.host && a.port == b.port
}

fn invalid(reason: &'static str) -> Error {
    Error::InvalidRoute { reason }
}

#[cfg(test)]
mod tests;
