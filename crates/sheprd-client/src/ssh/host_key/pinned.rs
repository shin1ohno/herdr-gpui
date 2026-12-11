//! Host keys on iPadOS, pinned in the app's own known hosts file through the
//! in-process client (docs/ios.md, "Host keys"). A host with any pin treats
//! every other key, of any type, as changed and refused; only a host with
//! none is offered for approval, and only from Add Device. Approval pins the
//! exact keys the scan saw, inside the client's lock, after checking the host
//! gained no pin meanwhile. A changed key is resolved only by forgetting the
//! pins after the user compared them with what the host offers now.
//!
//! A routed scan (C2.8) reads the destination's key through its jump hosts,
//! under the pin name the app gives, and approval pins it under that name.
use super::{HostKeyFingerprint, HostKeyScan, NewHostKey};
use crate::ssh::{Error, RouteSpec, SshFailure, in_process, ipad, routes};
use crate::{Result, catalog::validate_target};
use herdr_ssh::{HostKey, PinName, Pins, Scan, Target};
use std::sync::atomic::AtomicBool;

/// Connects to `target` without authenticating, only to learn its host key
/// against the pins, so an unverified host never learns the user name.
/// Blocks on the network: call it from a background thread.
pub fn scan_host_key(target: &str) -> Result<HostKeyScan> {
    validate_target(target)?;
    let parsed = in_process::parse(target)?;
    let known_hosts = in_process::known_hosts_path()?;
    let pins = herdr_ssh::KnownHosts::new(&known_hosts)
        .pins(&parsed.pin_name())
        .map_err(in_process::Error::Ssh)?;
    Ok(match scan(&parsed, &pins)? {
        Ok(Scan::Trusted) => HostKeyScan::Trusted,
        Ok(Scan::New(keys)) => {
            tracing::info!(
                category = "host_key",
                keys = keys.len(),
                "host offered a new key"
            );
            HostKeyScan::New(new_key(parsed.pin_name(), keys, known_hosts)?)
        }
        Ok(Scan::Changed { .. }) => {
            tracing::warn!(category = "host_key", "host offered a changed key");
            HostKeyScan::Refused(SshFailure::HostKey)
        }
        Err(failure) => {
            tracing::warn!(category = "host_key", ?failure, "host key check failed");
            HostKeyScan::Refused(failure)
        }
    })
}

/// Pins the keys the user approved. A host that gained a pin since the scan
/// is refused as a changed key, never overwritten. Blocks on disk: call it
/// from a background thread.
pub fn trust_host_key(key: &NewHostKey) -> Result<()> {
    match herdr_ssh::KnownHosts::new(&key.known_hosts).trust(&key.pin_name, &key.keys) {
        Ok(()) => {
            tracing::info!(category = "host_key", "trusted a new host key");
            Ok(())
        }
        Err(herdr_ssh::Error::PinnedMeanwhile) => {
            tracing::warn!(
                category = "host_key",
                "host gained a trusted key before approval"
            );
            Err(Error::Refused(SshFailure::HostKey).into())
        }
        Err(error) => Err(in_process::Error::Ssh(error).into()),
    }
}

/// A host whose offered key matches none of its pins, for the user to
/// compare before forgetting the pins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostKeyChange {
    /// Every key pinned for the host now.
    pub pinned: Vec<HostKeyFingerprint>,
    /// What the host offers instead. Trusting it with [`trust_host_key`]
    /// succeeds only once the pins are forgotten.
    pub offered: NewHostKey,
    /// The exact pins the user reviewed, rechecked before forgetting them.
    pins: Pins,
}

/// What `target` offers against what is pinned for it, or `None` when its
/// key is not a changed one: it matches a pin, or nothing is pinned. Blocks
/// on the network: call it from a background thread.
pub fn changed_host_key(target: &str) -> Result<Option<HostKeyChange>> {
    validate_target(target)?;
    let parsed = in_process::parse(target)?;
    let known_hosts = in_process::known_hosts_path()?;
    let pins = herdr_ssh::KnownHosts::new(&known_hosts)
        .pins(&parsed.pin_name())
        .map_err(in_process::Error::Ssh)?;
    let Pins::Keys(pinned) = &pins else {
        return Ok(None);
    };
    let pinned = pinned.iter().map(ipad::describe).collect();
    match scan(&parsed, &pins)? {
        Ok(Scan::Changed { offered }) => Ok(Some(HostKeyChange {
            pinned,
            offered: new_key(parsed.pin_name(), vec![offered], known_hosts)?,
            pins,
        })),
        Ok(Scan::Trusted | Scan::New(_)) => Ok(None),
        Err(failure) => Err(Error::Refused(failure).into()),
    }
}

/// Removes the exact keys the user compared with
/// the [`HostKeyChange`] and confirmed, under the change's own pin name. The
/// next connection then fails as an untrusted host until a key is approved.
/// Blocks on disk: call it from a background thread. A concurrent change
/// refuses the stale confirmation.
pub fn forget_host_key(change: &HostKeyChange) -> Result<()> {
    herdr_ssh::KnownHosts::new(&change.offered.known_hosts)
        .forget_if_matches(&change.offered.pin_name, &change.pins)
        .map_err(in_process::Error::Ssh)?;
    tracing::info!(category = "host_key", "forgot a host's pinned keys");
    Ok(())
}

/// The scan, with a connection failure as its class. Nothing stops it but
/// its own deadline, as the desktop scan's.
fn scan(target: &Target, pins: &Pins) -> Result<std::result::Result<Scan, SshFailure>> {
    match herdr_ssh::scan(target, pins, &AtomicBool::new(false)) {
        Ok(scan) => Ok(Ok(scan)),
        Err(herdr_ssh::Error::Failure(failure)) => Ok(Err(ipad::ssh_failure(failure))),
        Err(error) => Err(in_process::Error::Ssh(error).into()),
    }
}

fn new_key(
    pin_name: PinName,
    keys: Vec<HostKey>,
    known_hosts: std::path::PathBuf,
) -> Result<NewHostKey> {
    if keys.is_empty() {
        return Err(crate::Error::RemoteOutput);
    }
    let mut fingerprints: Vec<HostKeyFingerprint> = Vec::new();
    for fingerprint in keys.iter().map(ipad::describe) {
        if !fingerprints
            .iter()
            .any(|known| known.fingerprint == fingerprint.fingerprint)
        {
            fingerprints.push(fingerprint);
        }
    }
    Ok(NewHostKey {
        fingerprints,
        known_hosts,
        pin_name,
        keys,
    })
}

/// What one routed scan found (C2.8). `Trusted` and `Changed` carry the
/// fingerprints of the pins this scan compared against, read once under the
/// spec's pin name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoutedScan {
    /// Nothing is pinned under the spec's name; approval pins the offered
    /// keys under it ([`NewHostKey::pin_name`]).
    New(NewHostKey),
    Trusted {
        pinned: Vec<HostKeyFingerprint>,
    },
    Changed {
        pinned: Vec<HostKeyFingerprint>,
        offered: Vec<HostKeyFingerprint>,
    },
    /// The destination's connection failed for this reason.
    Refused(SshFailure),
}

/// Reads the key `spec`'s destination offers, through the spec's jumps,
/// without authenticating there, for a saved host or one being added. A jump
/// with no pin, or one that shares a key with the destination, is refused
/// before anything is connected; a jump that fails is
/// [`Error::Jump`](crate::ssh::Error::Jump). The device key is read only for
/// a route with jumps. Blocks on the network: call it from a background
/// thread.
pub fn scan_host_key_routed(spec: &RouteSpec) -> Result<RoutedScan> {
    let known_hosts = in_process::known_hosts_path()?;
    let file = herdr_ssh::KnownHosts::new(&known_hosts);
    let key = if spec.jumps().is_empty() {
        None
    } else {
        Some(in_process::client_key()?)
    };
    let stop = AtomicBool::new(false);
    let found = routes::scan(
        spec,
        |name| file.pins(name),
        |route, target, pins| match &key {
            None => herdr_ssh::scan(target, pins, &stop),
            Some(key) => herdr_ssh::scan_via(route, target, pins, key, &stop),
        },
    )?;
    // The pin name is a host's name, so only the outcome's class is logged.
    let scanned = match found {
        routes::Found::New { pin_name, keys } => {
            RoutedScan::New(new_key(pin_name, keys, known_hosts)?)
        }
        routes::Found::Trusted { pinned } => RoutedScan::Trusted { pinned },
        routes::Found::Changed { pinned, offered } => RoutedScan::Changed { pinned, offered },
        routes::Found::Refused(failure) => RoutedScan::Refused(failure),
    };
    let outcome = match &scanned {
        RoutedScan::New(_) => "new",
        RoutedScan::Trusted { .. } => "trusted",
        RoutedScan::Changed { .. } => "changed",
        RoutedScan::Refused(_) => "refused",
    };
    tracing::info!(
        category = "host_key",
        jumps = spec.jumps().len(),
        outcome,
        "routed host key scan"
    );
    Ok(scanned)
}
