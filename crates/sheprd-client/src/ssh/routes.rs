//! The route table (C2.7): through which jump hosts each saved target is
//! reached, and the name each host's keys are pinned under. The app resolves
//! every route and publishes the table; this module only checks it and reads
//! pins under the names it carries. It never computes a pin name, beyond a
//! target's own before the first publication, and never follows a route.
//!
//! Every iPadOS entry point that takes a saved target resolves it here: the
//! bridge, `run_ssh_command`, `exec_ssh_stream`, the probe and port forwards.
//! Before the first `set_routes` a target is dialled directly under its own
//! pin name, as before routes existed. Once a table is published a target it
//! does not list is refused, and a refused publication leaves an empty
//! table, so a bad table never lets a host be dialled the way it was before.
//!
//! The types are built on every Unix target, so the app can build its
//! table anywhere (`herdr-ssh` has no content off Unix). Off iPadOS
//! `set_routes` accepts any table and keeps nothing. Resolution and the
//! routed scan's core are built on iPadOS and in this crate's Unix tests;
//! the table itself and the functions that read the Keychain, the known
//! hosts file or the network are iPadOS's.

#[cfg(any(target_os = "ios", test))]
use super::{Error, HostKeyFingerprint, SshFailure, ipad};
#[cfg(any(target_os = "ios", test))]
use herdr_ssh::{Failure, HostKey, JumpFailure, Leg, Scan};
use herdr_ssh::{MAX_JUMPS, PinName, Pins, Route, Target};
#[cfg(any(target_os = "ios", test))]
use std::collections::HashMap;
use std::time::Duration;

/// The most targets one table holds.
pub const MAX_ROUTED_HOSTS: usize = 32;

/// Added to each fixed budget of a connection per jump of its route (C2.4).
pub const JUMP_ALLOWANCE: Duration = Duration::from_secs(2);

/// One hop of a resolved route: where its leg connects and the name its
/// pins are under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hop {
    target: Target,
    pin_name: PinName,
}

impl Hop {
    pub fn new(target: Target, pin_name: PinName) -> Self {
        Self { target, pin_name }
    }

    pub fn target(&self) -> &Target {
        &self.target
    }

    pub fn pin_name(&self) -> &PinName {
        &self.pin_name
    }
}

/// A fully resolved route for one target: its own pin name and every jump,
/// first contacted first. The app resolves it; this crate only checks it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteSpec {
    target: Target,
    pin_name: PinName,
    jumps: Vec<Hop>,
}

impl RouteSpec {
    /// Refuses with [`herdr_ssh::Error::InvalidRoute`] more than
    /// [`MAX_JUMPS`] jumps, and a (host, port) or a pin name that the jumps
    /// and the target name twice. No jump is a direct connection.
    pub fn new(target: Target, pin_name: PinName, jumps: Vec<Hop>) -> herdr_ssh::Result<Self> {
        if jumps.len() > MAX_JUMPS {
            return Err(invalid("a route has at most 3 jump hosts"));
        }
        let hosts: Vec<(&Target, &PinName)> = jumps
            .iter()
            .map(|hop| (&hop.target, &hop.pin_name))
            .chain(std::iter::once((&target, &pin_name)))
            .collect();
        for (index, (host, name)) in hosts.iter().enumerate() {
            for (earlier, earlier_name) in hosts.iter().take(index) {
                if earlier.host == host.host && earlier.port == host.port {
                    return Err(invalid("a route names one host and port twice"));
                }
                if earlier_name == name {
                    return Err(invalid("a route names one pin name twice"));
                }
            }
        }
        Ok(Self {
            target,
            pin_name,
            jumps,
        })
    }

    pub fn target(&self) -> &Target {
        &self.target
    }

    pub fn pin_name(&self) -> &PinName {
        &self.pin_name
    }

    pub fn jumps(&self) -> &[Hop] {
        &self.jumps
    }

    /// The route with every leg's pins, read once each under the names this
    /// spec carries: a jump without pins is refused as its own unknown key,
    /// and a destination that shares a key with a jump as
    /// [`Error::RouteKeyShared`] (F-5). Nothing is connected.
    #[cfg(any(target_os = "ios", test))]
    pub(crate) fn resolve(
        &self,
        pins: impl Fn(&PinName) -> herdr_ssh::Result<Pins>,
    ) -> Result<Resolved, Refusal> {
        let mut legs = Vec::with_capacity(self.jumps.len());
        let mut jump_keys = Vec::with_capacity(self.jumps.len());
        for (leg, hop) in self.jumps.iter().enumerate() {
            let hop_pins = pins(&hop.pin_name).map_err(Refusal::Client)?;
            // An unpinned jump is no leg: nothing reaches it, and the user
            // must approve its key first.
            let Ok(jump) = Leg::pinned(hop.target.clone(), &hop_pins) else {
                return Err(Refusal::Route(Error::Jump {
                    leg,
                    failure: JumpFailure::Session(Failure::HostKeyUnknown),
                }));
            };
            legs.push(jump);
            jump_keys.push(keys(hop_pins));
        }
        let destination = pins(&self.pin_name).map_err(Refusal::Client)?;
        if let Pins::Keys(own) = &destination
            && !shared_keys_allowed()
            && let Some(leg) = jump_keys
                .iter()
                .position(|keys| keys.iter().any(|key| own.contains(key)))
        {
            return Err(Refusal::Route(Error::RouteKeyShared { leg }));
        }
        let route = if legs.is_empty() {
            Route::direct()
        } else {
            Route::through(legs).map_err(Refusal::Client)?
        };
        Ok(Resolved {
            route,
            target: self.target.clone(),
            pin_name: self.pin_name.clone(),
            pins: destination,
        })
    }
}

fn invalid(reason: &'static str) -> herdr_ssh::Error {
    herdr_ssh::Error::InvalidRoute { reason }
}

#[cfg(any(target_os = "ios", test))]
fn keys(pins: Pins) -> Vec<HostKey> {
    match pins {
        Pins::None => Vec::new(),
        Pins::Keys(keys) => keys,
    }
}

/// Why [`set_routes`](super::set_routes) refused a table. The table it
/// leaves is empty, never a part of the one given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RouteTableError {
    // keep-sorted start
    #[error("the route table lists one host twice")]
    Duplicate,
    #[error("a route is filed under another host than its own")]
    KeyMismatch,
    #[error("the route table lists {count} hosts; the limit is 32")]
    TooMany { count: usize },
    // keep-sorted end
}

/// A target as a connection reaches it: its route with every jump's pins,
/// and its own pin name and pins.
#[derive(Debug, Clone)]
pub struct Resolved {
    pub route: Route,
    pub target: Target,
    pub pin_name: PinName,
    pub pins: Pins,
}

#[cfg(any(target_os = "ios", test))]
impl Resolved {
    /// [`JUMP_ALLOWANCE`] for each jump of the route.
    pub(crate) fn allowance(&self) -> Duration {
        let jumps = u32::try_from(self.route.jumps().len()).unwrap_or(u32::MAX);
        JUMP_ALLOWANCE.saturating_mul(jumps)
    }
}

/// Why a route was not resolved: this crate's own refusal, or `herdr-ssh`'s
/// (a target that does not parse, an unreadable known hosts file).
#[cfg(any(target_os = "ios", test))]
#[derive(Debug)]
pub(crate) enum Refusal {
    Route(Error),
    Client(herdr_ssh::Error),
}

#[cfg(target_os = "ios")]
impl From<Refusal> for crate::Error {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::Route(error) => error.into(),
            Refusal::Client(error) => super::in_process::Error::Ssh(error).into(),
        }
    }
}

/// What the last [`set_routes`](super::set_routes) left.
#[cfg(any(target_os = "ios", test))]
#[derive(Debug, Default)]
pub(crate) enum Table {
    /// Nothing was published yet: every target is direct, under its own
    /// pin name.
    #[default]
    Unpublished,
    /// Every saved host's route; empty after a refused publication.
    Published(HashMap<Target, RouteSpec>),
}

#[cfg(any(target_os = "ios", test))]
impl Table {
    /// Replaces the table with `entries`: at most [`MAX_ROUTED_HOSTS`], each
    /// filed under its own target, none twice. A refused table leaves an
    /// empty published one; it is never truncated.
    pub(crate) fn publish(
        &mut self,
        entries: Vec<(String, RouteSpec)>,
    ) -> Result<(), RouteTableError> {
        let (routes, published) = match checked(entries) {
            Ok(routes) => (routes, Ok(())),
            Err(error) => (HashMap::new(), Err(error)),
        };
        *self = Self::Published(routes);
        published
    }

    /// How many jumps the route to `target` has; 0 for a target the table
    /// does not list.
    pub(crate) fn jumps(&self, target: &str) -> usize {
        match (self, Target::parse(target)) {
            (Self::Published(routes), Ok(target)) => {
                routes.get(&target).map_or(0, |spec| spec.jumps.len())
            }
            _ => 0,
        }
    }

    /// `target` as a connection reaches it, with `pins` reading the known
    /// hosts file.
    pub(crate) fn resolve(
        &self,
        target: &str,
        pins: impl Fn(&PinName) -> herdr_ssh::Result<Pins>,
    ) -> Result<Resolved, Refusal> {
        let target = Target::parse(target).map_err(Refusal::Client)?;
        match self {
            Self::Unpublished => {
                let pin_name = target.pin_name();
                let pins = pins(&pin_name).map_err(Refusal::Client)?;
                Ok(Resolved {
                    route: Route::direct(),
                    target,
                    pin_name,
                    pins,
                })
            }
            Self::Published(routes) => routes
                .get(&target)
                .ok_or(Refusal::Route(Error::RouteUnknown))?
                .resolve(pins),
        }
    }
}

#[cfg(any(target_os = "ios", test))]
fn checked(
    entries: Vec<(String, RouteSpec)>,
) -> Result<HashMap<Target, RouteSpec>, RouteTableError> {
    if entries.len() > MAX_ROUTED_HOSTS {
        return Err(RouteTableError::TooMany {
            count: entries.len(),
        });
    }
    let mut routes = HashMap::with_capacity(entries.len());
    for (key, spec) in entries {
        if Target::parse(&key).ok().as_ref() != Some(&spec.target) {
            return Err(RouteTableError::KeyMismatch);
        }
        if routes.insert(spec.target.clone(), spec).is_some() {
            return Err(RouteTableError::Duplicate);
        }
    }
    Ok(routes)
}

/// What one routed scan found. Trusted and Changed carry the fingerprints
/// of the pins this scan compared against, read once under the spec's pin
/// name; New carries that name, which an approval pins under.
#[cfg(any(target_os = "ios", test))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Found {
    New {
        pin_name: PinName,
        keys: Vec<HostKey>,
    },
    Trusted {
        pinned: Vec<HostKeyFingerprint>,
    },
    Changed {
        pinned: Vec<HostKeyFingerprint>,
        offered: Vec<HostKeyFingerprint>,
    },
    Refused(SshFailure),
}

/// Scans `spec`'s destination through its jumps (C2.8): the spec is
/// resolved as for a connection, so an unpinned jump or a key shared with a
/// jump is refused before anything is connected, and `scanner` is called
/// once, with the route, never for the destination alone.
#[cfg(any(target_os = "ios", test))]
pub(crate) fn scan(
    spec: &RouteSpec,
    pins: impl Fn(&PinName) -> herdr_ssh::Result<Pins>,
    scanner: impl FnOnce(&Route, &Target, &Pins) -> herdr_ssh::Result<Scan>,
) -> Result<Found, Refusal> {
    let resolved = spec.resolve(pins)?;
    let pinned = || -> Vec<HostKeyFingerprint> {
        match &resolved.pins {
            Pins::None => Vec::new(),
            Pins::Keys(keys) => keys.iter().map(ipad::describe).collect(),
        }
    };
    match scanner(&resolved.route, &resolved.target, &resolved.pins) {
        Ok(Scan::New(keys)) => Ok(Found::New {
            pin_name: resolved.pin_name.clone(),
            keys,
        }),
        Ok(Scan::Trusted) => Ok(Found::Trusted { pinned: pinned() }),
        Ok(Scan::Changed { offered }) => Ok(Found::Changed {
            pinned: pinned(),
            offered: vec![ipad::describe(&offered)],
        }),
        Err(herdr_ssh::Error::Failure(failure)) => Ok(Found::Refused(ipad::ssh_failure(failure))),
        Err(herdr_ssh::Error::Jump { leg, failure }) => {
            Err(Refusal::Route(Error::Jump { leg, failure }))
        }
        Err(error) => Err(Refusal::Client(error)),
    }
}

// F-5's mutant: the key disjointness check is skipped on this thread.
#[cfg(test)]
thread_local! {
    static SHARED_KEYS_ALLOWED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
fn shared_keys_allowed() -> bool {
    SHARED_KEYS_ALLOWED.with(std::cell::Cell::get)
}

/// Outside tests the check always runs.
#[cfg(all(target_os = "ios", not(test)))]
fn shared_keys_allowed() -> bool {
    false
}

#[cfg(target_os = "ios")]
mod table {
    use super::{Resolved, RouteSpec, RouteTableError, Table};
    use crate::ssh::in_process;
    use std::sync::{PoisonError, RwLock};

    static TABLE: RwLock<Table> = RwLock::new(Table::Unpublished);

    /// Publishes every saved host's route, replacing the table at once. A
    /// refused table publishes an empty one and returns why, so every saved
    /// host is refused until a valid table replaces it.
    pub fn set_routes(entries: Vec<(String, RouteSpec)>) -> Result<(), RouteTableError> {
        let published = TABLE
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .publish(entries);
        if let Err(error) = &published {
            tracing::warn!(category = "ssh", %error, "route table refused");
        }
        published
    }

    /// How many jumps the published route to `target` has; 0 when it is
    /// direct or not listed.
    pub fn route_jumps(target: &str) -> usize {
        TABLE
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .jumps(target)
    }

    /// `target` as a connection reaches it, with its pins and every jump's
    /// read from the app's known hosts file. Blocks on that file: call it off
    /// the UI thread.
    pub fn resolve(target: &str) -> crate::Result<Resolved> {
        let known_hosts = in_process::known_hosts()?;
        Ok(TABLE
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .resolve(target, |name| known_hosts.pins(name))?)
    }
}

#[cfg(target_os = "ios")]
pub use table::{resolve, route_jumps, set_routes};

/// Off iPadOS nothing reads a route table: any table is accepted and none is
/// kept (C2.7).
#[cfg(not(target_os = "ios"))]
pub fn set_routes(_entries: Vec<(String, RouteSpec)>) -> Result<(), RouteTableError> {
    Ok(())
}

#[cfg(test)]
mod tests;
