#![allow(clippy::unwrap_used)] // Test fixtures only.
//! The route table and its resolution (C2.7, FT-20, FT-21), the routed scan's
//! core (C2.8, FT-24), and key disjointness (F-5, FT-25) against a real
//! known hosts file and a fake scanner. Nothing here connects anywhere.

use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use herdr_ssh::KnownHosts;
use std::cell::Cell;

/// The `known_hosts` fields of a test ed25519 key: any 32 bytes are a key to
/// the pin store, which compares keys and never verifies with them.
fn key_fields(seed: u8) -> String {
    let mut blob = Vec::new();
    for field in [&b"ssh-ed25519"[..], &[seed; 32][..]] {
        blob.extend_from_slice(&u32::try_from(field.len()).unwrap().to_be_bytes());
        blob.extend_from_slice(field);
    }
    format!("ssh-ed25519 {}", STANDARD.encode(blob))
}

/// A known hosts file pinning each name to the key of its seed.
struct Pinned {
    _dir: tempfile::TempDir,
    file: KnownHosts,
}

impl Pinned {
    fn new(lines: &[(&str, u8)]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("known_hosts");
        let text: String = lines
            .iter()
            .map(|(name, seed)| format!("{name} {}\n", key_fields(*seed)))
            .collect();
        std::fs::write(&path, text).unwrap();
        Self {
            _dir: dir,
            file: KnownHosts::new(path),
        }
    }

    fn pins(&self, name: &PinName) -> herdr_ssh::Result<Pins> {
        self.file.pins(name)
    }

    fn keys(&self, name: &str) -> Vec<HostKey> {
        match self.file.pins(&PinName::alias(name).unwrap()).unwrap() {
            Pins::Keys(keys) => keys,
            Pins::None => panic!("nothing pinned under {name}"),
        }
    }
}

fn target(text: &str) -> Target {
    Target::parse(text).unwrap()
}

fn alias(text: &str) -> PinName {
    PinName::alias(text).unwrap()
}

fn hop(text: &str, pin_name: &str) -> Hop {
    Hop::new(target(text), alias(pin_name))
}

/// `me@dest:2222` behind two jumps, its keys pinned under the alias `dest`.
fn routed() -> RouteSpec {
    RouteSpec::new(
        target("me@dest:2222"),
        alias("dest"),
        vec![hop("me@jump1", "jump1"), hop("me@jump2:2200", "jump2")],
    )
    .unwrap()
}

/// The alias and the target's own name pin different keys, so reading
/// under the wrong one is visible.
fn pinned() -> Pinned {
    Pinned::new(&[("jump1", 1), ("jump2", 2), ("dest", 3), ("[dest]:2222", 4)])
}

fn is_invalid_route(result: &herdr_ssh::Result<RouteSpec>) -> bool {
    matches!(result, Err(herdr_ssh::Error::InvalidRoute { .. }))
}

/// FT-20: `RouteSpec::new` refuses more than three jumps, a host and port or
/// a pin name named twice, and accepts a direct route.
#[test]
fn a_route_spec_holds_its_invariants() {
    let direct = RouteSpec::new(target("me@dest"), alias("dest"), Vec::new()).unwrap();
    assert!(direct.jumps().is_empty());
    let three = (1..=3)
        .map(|n| hop(&format!("me@jump{n}"), &format!("jump{n}")))
        .collect::<Vec<_>>();
    assert!(RouteSpec::new(target("me@dest"), alias("dest"), three.clone()).is_ok());
    let mut four = three;
    four.push(hop("me@jump4", "jump4"));
    assert!(is_invalid_route(&RouteSpec::new(
        target("me@dest"),
        alias("dest"),
        four
    )));
    // One host and port twice, the users aside, among the jumps or with
    // the destination.
    assert!(is_invalid_route(&RouteSpec::new(
        target("me@dest"),
        alias("dest"),
        vec![hop("me@jump1", "a"), hop("you@jump1:22", "b")],
    )));
    assert!(is_invalid_route(&RouteSpec::new(
        target("me@dest:2222"),
        alias("dest"),
        vec![hop("you@dest:2222", "a")],
    )));
    // One pin name twice.
    assert!(is_invalid_route(&RouteSpec::new(
        target("me@dest"),
        alias("dest"),
        vec![hop("me@jump1", "dest")],
    )));
    assert!(is_invalid_route(&RouteSpec::new(
        target("me@dest"),
        alias("dest"),
        vec![hop("me@jump1", "same"), hop("me@jump2", "same")],
    )));
    // The same host on another port is another host.
    assert!(
        RouteSpec::new(
            target("me@dest:2222"),
            alias("dest"),
            vec![hop("me@dest", "outer")],
        )
        .is_ok()
    );
}

fn entry(spec: &RouteSpec, key: &str) -> (String, RouteSpec) {
    (key.to_owned(), spec.clone())
}

fn is_unknown(result: Result<Resolved, Refusal>) -> bool {
    matches!(result, Err(Refusal::Route(Error::RouteUnknown)))
}

/// FT-20: a table is refused whole, never truncated, and a refusal leaves
/// an empty published table in place of the previous one.
#[test]
fn a_refused_table_publishes_nothing() {
    let pinned = pinned();
    let pins = |name: &PinName| pinned.pins(name);
    let direct = |n: usize| {
        let text = format!("me@host{n}");
        RouteSpec::new(target(&text), alias(&format!("host{n}")), Vec::new()).unwrap()
    };
    let mut table = Table::default();
    table
        .publish(vec![entry(&routed(), "me@dest:2222")])
        .unwrap();
    assert!(table.resolve("me@dest:2222", pins).is_ok());

    let too_many: Vec<_> = (0..=MAX_ROUTED_HOSTS)
        .map(|n| entry(&direct(n), &format!("me@host{n}")))
        .collect();
    assert_eq!(
        table.publish(too_many),
        Err(RouteTableError::TooMany { count: 33 })
    );
    // Neither the old table nor the first 32 of the refused one.
    assert!(is_unknown(table.resolve("me@dest:2222", pins)));
    assert!(is_unknown(table.resolve("me@host0", pins)));

    let at_most: Vec<_> = (0..MAX_ROUTED_HOSTS)
        .map(|n| entry(&direct(n), &format!("me@host{n}")))
        .collect();
    table.publish(at_most).unwrap();
    assert_eq!(table.jumps("me@host31"), 0);
    assert!(!is_unknown(table.resolve("me@host31", pins)));

    for refused in [
        // A key that does not parse, or names another target.
        (
            vec![entry(&routed(), "dest:2222")],
            RouteTableError::KeyMismatch,
        ),
        (
            vec![entry(&routed(), "me@dest")],
            RouteTableError::KeyMismatch,
        ),
        (
            vec![entry(&routed(), "you@dest:2222")],
            RouteTableError::KeyMismatch,
        ),
        // The same target twice, as written or once normalized.
        (
            vec![
                entry(&routed(), "me@dest:2222"),
                entry(&routed(), "me@DEST:2222"),
            ],
            RouteTableError::Duplicate,
        ),
    ] {
        let mut table = Table::default();
        table.publish(vec![entry(&direct(0), "me@host0")]).unwrap();
        assert_eq!(table.publish(refused.0), Err(refused.1));
        assert!(is_unknown(table.resolve("me@host0", pins)));
        assert!(is_unknown(table.resolve("me@dest:2222", pins)));
    }

    // An accepted table replaces the previous one whole.
    let mut table = Table::default();
    table.publish(vec![entry(&direct(0), "me@host0")]).unwrap();
    table
        .publish(vec![entry(&routed(), "me@dest:2222")])
        .unwrap();
    assert!(is_unknown(table.resolve("me@host0", pins)));
    assert_eq!(table.jumps("me@dest:2222"), 2);
}

/// FT-21: a published target resolves through its spec, with every pin read
/// under the spec's names; the target's own name is not read.
#[test]
fn a_published_route_reads_pins_under_the_specs_names() {
    let pinned = pinned();
    let read = Cell::new(Vec::new());
    let pins = |name: &PinName| {
        let mut names = read.take();
        names.push(name.as_str().to_owned());
        read.set(names);
        pinned.pins(name)
    };
    let mut table = Table::default();
    table
        .publish(vec![entry(&routed(), "me@dest:2222")])
        .unwrap();
    let resolved = table.resolve("me@dest:2222", pins).unwrap();
    assert_eq!(read.take(), ["jump1", "jump2", "dest"]);
    assert_eq!(resolved.target, target("me@dest:2222"));
    assert_eq!(resolved.pin_name, alias("dest"));
    // The alias's key, not the one pinned under `[dest]:2222`.
    assert_eq!(resolved.pins, Pins::Keys(pinned.keys("dest")));
    let jumps: Vec<&Target> = resolved
        .route
        .jumps()
        .iter()
        .map(|leg| leg.target())
        .collect();
    assert_eq!(jumps, [&target("me@jump1"), &target("me@jump2:2200")]);
    // Two jumps, two allowances (C2.4).
    assert_eq!(resolved.allowance(), JUMP_ALLOWANCE * 2);
    assert_eq!(table.jumps("me@dest:2222"), 2);
}

/// FT-21: the table's states. Before any publication a target is direct
/// under its own name; once published, a target it does not list is
/// refused, and an unparsable one is `herdr-ssh`'s refusal.
#[test]
fn the_tables_states_decide_how_a_target_resolves() {
    let pinned = pinned();
    let pins = |name: &PinName| pinned.pins(name);
    let table = Table::default();
    let direct = table.resolve("me@dest:2222", pins).unwrap();
    assert!(direct.route.jumps().is_empty());
    assert_eq!(direct.pin_name, target("me@dest:2222").pin_name());
    assert_eq!(direct.pins, Pins::Keys(pinned.file_keys("[dest]:2222")));
    assert_eq!(direct.allowance(), Duration::ZERO);
    assert_eq!(table.jumps("me@dest:2222"), 0);

    let mut table = Table::default();
    table
        .publish(vec![entry(&routed(), "me@dest:2222")])
        .unwrap();
    assert!(is_unknown(table.resolve("me@other", pins)));
    assert_eq!(table.jumps("me@other"), 0);
    assert!(matches!(
        table.resolve("not a target", pins),
        Err(Refusal::Client(herdr_ssh::Error::InvalidTarget { .. }))
    ));
}

/// A jump with no pin under its name is refused as that jump's unknown key,
/// before anything else is read.
#[test]
fn an_unpinned_jump_is_refused_as_its_own_unknown_key() {
    let pinned = Pinned::new(&[("jump1", 1), ("dest", 3)]);
    let refused = routed().resolve(|name| pinned.pins(name));
    assert!(matches!(
        refused,
        Err(Refusal::Route(Error::Jump {
            leg: 1,
            failure: JumpFailure::Session(Failure::HostKeyUnknown),
        }))
    ));
}

impl Pinned {
    /// The keys pinned under a target's own name, which no alias can name.
    fn file_keys(&self, name: &str) -> Vec<HostKey> {
        let own = target(&format!("me@{}", name.replace(['[', ']'], "")));
        match self.file.pins(&own.pin_name()).unwrap() {
            Pins::Keys(keys) => keys,
            Pins::None => panic!("nothing pinned under {name}"),
        }
    }
}

fn described(keys: &[HostKey]) -> Vec<HostKeyFingerprint> {
    keys.iter().map(ipad::describe).collect()
}

/// What a fake scanner was called with.
#[derive(Default)]
struct Calls {
    count: Cell<usize>,
    jumps: Cell<Vec<Target>>,
    target: Cell<Option<Target>>,
    pins: Cell<Option<Pins>>,
}

impl Calls {
    fn scanner(
        &self,
        answer: herdr_ssh::Result<Scan>,
    ) -> impl FnOnce(&Route, &Target, &Pins) -> herdr_ssh::Result<Scan> + '_ {
        move |route, target, pins| {
            self.count.set(self.count.get() + 1);
            self.jumps.set(
                route
                    .jumps()
                    .iter()
                    .map(|leg| leg.target().clone())
                    .collect(),
            );
            self.target.set(Some(target.clone()));
            self.pins.set(Some(pins.clone()));
            answer
        }
    }
}

/// FT-24: the scanner is called once, through the spec's jumps, with the
/// pins under the spec's name, and each answer keeps that name and those
/// pins.
#[test]
fn a_routed_scan_compares_against_the_pins_under_the_specs_name() {
    let pinned = pinned();
    let pins = |name: &PinName| pinned.pins(name);
    let spec = routed();
    let alias_keys = pinned.keys("dest");
    let calls = Calls::default();
    // Each outcome is taken apart, as the iPad's wrapper does, so every
    // field is read.
    match scan(&spec, pins, calls.scanner(Ok(Scan::Trusted))).unwrap() {
        Found::Trusted { pinned } => assert_eq!(pinned, described(&alias_keys)),
        other => panic!("not trusted: {other:?}"),
    }
    assert_eq!(calls.count.get(), 1);
    assert_eq!(
        calls.jumps.take(),
        [target("me@jump1"), target("me@jump2:2200")]
    );
    assert_eq!(calls.target.take(), Some(target("me@dest:2222")));
    assert_eq!(calls.pins.take(), Some(Pins::Keys(alias_keys.clone())));

    // A new key is approved under the spec's own pin name.
    let offered = pinned.file_keys("[dest]:2222");
    let calls = Calls::default();
    let fresh = RouteSpec::new(
        target("me@fresh"),
        alias("fresh-alias"),
        spec.jumps().to_vec(),
    )
    .unwrap();
    match scan(&fresh, pins, calls.scanner(Ok(Scan::New(offered.clone())))).unwrap() {
        Found::New { pin_name, keys } => {
            assert_eq!(pin_name, alias("fresh-alias"));
            assert_eq!(keys, offered);
        }
        other => panic!("not new: {other:?}"),
    }
    assert_eq!(calls.pins.take(), Some(Pins::None));

    let calls = Calls::default();
    let changed = scan(
        &spec,
        pins,
        calls.scanner(Ok(Scan::Changed {
            offered: offered[0].clone(),
        })),
    );
    match changed.unwrap() {
        Found::Changed {
            pinned,
            offered: shown,
        } => {
            assert_eq!(pinned, described(&alias_keys));
            assert_eq!(shown, described(&offered));
        }
        other => panic!("not changed: {other:?}"),
    }
    assert_eq!(calls.count.get(), 1);
}

/// FT-24: the destination's failure is its class; a jump's is the route's
/// own error, with its leg; anything else is `herdr-ssh`'s.
#[test]
fn a_routed_scan_reports_where_it_failed() {
    let pinned = pinned();
    let pins = |name: &PinName| pinned.pins(name);
    let spec = routed();
    let calls = Calls::default();
    let refused = scan(
        &spec,
        pins,
        calls.scanner(Err(Failure::HostKeyChanged.into())),
    );
    assert!(matches!(refused, Ok(Found::Refused(SshFailure::HostKey))));
    let calls = Calls::default();
    let jump = scan(
        &spec,
        pins,
        calls.scanner(Err(herdr_ssh::Error::Jump {
            leg: 1,
            failure: JumpFailure::Prohibited,
        })),
    );
    assert!(matches!(
        jump,
        Err(Refusal::Route(Error::Jump {
            leg: 1,
            failure: JumpFailure::Prohibited,
        }))
    ));
    let calls = Calls::default();
    let other = scan(
        &spec,
        pins,
        calls.scanner(Err(herdr_ssh::Error::PinnedMeanwhile)),
    );
    assert!(matches!(
        other,
        Err(Refusal::Client(herdr_ssh::Error::PinnedMeanwhile))
    ));
}

/// Why F-5's check failed: the scenario passing is `Ok`.
#[derive(Debug, PartialEq, Eq)]
enum Violation {
    /// A destination sharing a key with a jump was resolved or scanned.
    SharedKeyAccepted,
}

/// Runs `check` with F-5's check removed on this thread when `removed`.
fn with_check_removed<T>(removed: bool, check: impl FnOnce() -> T) -> T {
    SHARED_KEYS_ALLOWED.with(|allowed| allowed.set(removed));
    let result = check();
    SHARED_KEYS_ALLOWED.with(|allowed| allowed.set(false));
    result
}

/// FT-25: a destination whose pins share a key with a jump's is refused as
/// `RouteKeyShared` with the lowest such jump, by the table's resolution
/// (the bridge, commands, forwards), by the spec's own (the routed probe),
/// and by the routed scan, which then never calls its scanner.
fn ft25_check() -> Result<(), Violation> {
    // The destination also pins jump 2's key, and then jump 1's.
    let pinned = Pinned::new(&[
        ("jump1", 1),
        ("jump2", 2),
        ("dest", 2),
        ("dest", 1),
        ("dest", 3),
    ]);
    let pins = |name: &PinName| pinned.pins(name);
    let shared = |result: &Result<Resolved, Refusal>| {
        matches!(
            result,
            Err(Refusal::Route(Error::RouteKeyShared { leg: 0 }))
        )
    };
    let mut table = Table::default();
    table
        .publish(vec![entry(&routed(), "me@dest:2222")])
        .unwrap();
    if !shared(&table.resolve("me@dest:2222", pins)) {
        return Err(Violation::SharedKeyAccepted);
    }
    if !shared(&routed().resolve(pins)) {
        return Err(Violation::SharedKeyAccepted);
    }
    let calls = Calls::default();
    let scanned = scan(&routed(), pins, calls.scanner(Ok(Scan::Trusted)));
    if !matches!(
        scanned,
        Err(Refusal::Route(Error::RouteKeyShared { leg: 0 }))
    ) || calls.count.get() != 0
    {
        return Err(Violation::SharedKeyAccepted);
    }
    Ok(())
}

#[test]
fn ft25_a_key_shared_with_a_jump_is_refused_before_connecting() {
    assert_eq!(with_check_removed(false, ft25_check), Ok(()));
}

/// The negative control: without the check the same routes resolve and the
/// scanner is called, so the test above fails for its own reason.
#[test]
fn ft25_removing_the_disjointness_check_is_caught() {
    assert_eq!(
        with_check_removed(true, ft25_check),
        Err(Violation::SharedKeyAccepted)
    );
}

/// Keys are compared whole: a destination with keys of its own, none a
/// jump's, resolves.
#[test]
fn disjoint_keys_resolve() {
    let pinned = pinned();
    assert!(routed().resolve(|name| pinned.pins(name)).is_ok());
}
