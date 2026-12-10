//! FT-1, the refusals that need no host: `Route::through` and `Leg::pinned`.
//! The routed `exec_via` refusals, and that none of them reaches a host,
//! are in `tunnel/tests/route.rs`.

#![allow(clippy::unwrap_used)]

use super::*;
use crate::host_key::tests::ED25519;

fn pins() -> Pins {
    Pins::Keys(vec![
        HostKey::from_known_hosts("ssh-ed25519", ED25519).unwrap(),
    ])
}

fn leg(text: &str) -> Leg {
    Leg::pinned(Target::parse(text).unwrap(), &pins()).unwrap()
}

fn refused(route: Result<Route>) -> bool {
    matches!(route, Err(Error::InvalidRoute { .. }))
}

#[test]
fn a_route_has_one_to_three_jumps() {
    assert!(refused(Route::through(Vec::new())));
    let legs = ["a@j1", "a@j2", "a@j3", "a@j4"].map(leg);
    for count in 1..=MAX_JUMPS {
        let route = Route::through(legs[..count].to_vec()).unwrap();
        assert_eq!(route.jumps().len(), count);
    }
    assert!(refused(Route::through(legs.to_vec())));
    assert!(Route::direct().jumps().is_empty());
}

#[test]
fn a_route_names_each_host_and_port_once() {
    // Another user on the same host and port is the same jump.
    assert!(refused(Route::through(vec![leg("a@j1"), leg("b@J1.")])));
    assert!(refused(Route::through(vec![
        leg("a@j1:2222"),
        leg("a@j2"),
        leg("b@j1:2222"),
    ])));
    // The same host on another port is another jump.
    assert!(Route::through(vec![leg("a@j1"), leg("a@j1:2222")]).is_ok());
}

#[test]
fn the_destination_may_not_be_a_jump() {
    let route = Route::through(vec![leg("a@j1"), leg("a@j2:2200")]).unwrap();
    let refused_destination = |text: &str| {
        matches!(
            route.check_destination(&Target::parse(text).unwrap()),
            Err(Error::InvalidRoute { .. })
        )
    };
    assert!(refused_destination("b@j2:2200"));
    assert!(refused_destination("a@j1:22"));
    assert!(
        route
            .check_destination(&Target::parse("a@j2").unwrap())
            .is_ok()
    );
    assert!(
        Route::direct()
            .check_destination(&Target::parse("a@j1").unwrap())
            .is_ok()
    );
}

#[test]
fn a_leg_needs_a_pinned_key() {
    for pins in [Pins::None, Pins::Keys(Vec::new())] {
        assert!(matches!(
            Leg::pinned(Target::parse("a@j1").unwrap(), &pins),
            Err(Error::Failure(Failure::HostKeyUnknown))
        ));
    }
    let pinned = leg("a@j1");
    assert_eq!(pinned.target(), &Target::parse("a@j1").unwrap());
    assert_eq!(pinned.pins().len(), 1);
}

#[test]
fn the_first_hop_is_the_first_jump() {
    let destination = Target::parse("a@t").unwrap();
    assert_eq!(Route::direct().first_hop(&destination), &destination);
    let route = Route::through(vec![leg("a@j1"), leg("a@j2")]).unwrap();
    assert_eq!(route.first_hop(&destination).host, "j1");
}

fn sources(directory: &std::path::Path, files: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, files);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
}

/// FT-16's source check: this crate never asks a host, a jump included, to
/// listen for it (`tcpip-forward`, `streamlocal-forward@openssh.com`), so a
/// jump line's `port-forwarding` is used for `direct-tcpip` only.
#[test]
fn the_client_never_asks_a_host_to_listen() {
    let mut files = Vec::new();
    sources(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut files,
    );
    let text: String = files
        .iter()
        .map(|path| std::fs::read_to_string(path).unwrap())
        .collect();
    let calls = |name: &str| text.matches(&format!(".{name}(")).count();
    // Positive control: the same search finds the channel routes do open.
    assert!(files.len() > 20, "{} files", files.len());
    assert!(calls("channel_open_direct_tcpip") >= 1);
    for name in [
        "tcpip_forward",
        "cancel_tcpip_forward",
        "streamlocal_forward",
        "cancel_streamlocal_forward",
    ] {
        assert_eq!(calls(name), 0, "{name}");
    }
}
