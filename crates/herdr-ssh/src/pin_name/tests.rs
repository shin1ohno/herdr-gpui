//! FT-13, the alias table: what `PinName::alias` accepts and how it
//! normalizes it, and what it refuses.

#![allow(clippy::unwrap_used)]

use super::*;
use crate::Target;

fn alias(text: &str) -> String {
    PinName::alias(text).unwrap().as_str().to_owned()
}

fn refused(text: &str) -> bool {
    matches!(PinName::alias(text), Err(Error::InvalidAlias { .. }))
}

#[test]
fn aliases_in_the_host_name_grammar_are_accepted_and_normalized() {
    assert_eq!(alias("work-pro.home.local"), "work-pro.home.local");
    assert_eq!(alias("Work-Pro.Home.Local."), "work-pro.home.local");
    assert_eq!(alias("192.0.2.7"), "192.0.2.7");
    assert_eq!(alias("xn--bcher-kva.example"), "xn--bcher-kva.example");
    let longest = [
        "a".repeat(63),
        "b".repeat(63),
        "c".repeat(63),
        "d".repeat(61),
    ]
    .join(".");
    assert_eq!(longest.len(), 253);
    assert_eq!(alias(&longest), longest);
}

#[test]
fn aliases_outside_the_grammar_are_refused() {
    let too_long = [
        "a".repeat(63),
        "b".repeat(63),
        "c".repeat(63),
        "d".repeat(62),
    ]
    .join(".");
    assert_eq!(too_long.len(), 254);
    for text in [
        "a,b",
        "!a",
        "a b",
        "a\nb",
        "a\tb",
        "[a]:22",
        "a:22",
        "*.x",
        "?",
        "|1|c2FsdA==|aGFzaA==",
        "@x",
        "#x",
        "::1",
        "fe80::1",
        "[::1]",
        "",
        ".",
        "a..b",
        "-a",
        "bücher.example",
        too_long.as_str(),
    ] {
        assert!(refused(text), "{text:?} was accepted");
    }
}

#[test]
fn a_target_pin_name_is_its_known_hosts_name() {
    let name = |text: &str| Target::parse(text).unwrap().pin_name();
    assert_eq!(name("a@Mac.Local.").as_str(), "mac.local");
    assert_eq!(name("a@mac.local:2222").as_str(), "[mac.local]:2222");
    assert_eq!(name("a@[::1]:2200").as_str(), "[::1]:2200");
    assert!(name("a@[::1]").is_writable());
    assert_eq!(name("a@mac.local"), PinName::alias("mac.local").unwrap());
}

#[test]
fn a_name_from_a_target_built_by_hand_may_not_be_writable() {
    let target = Target {
        user: "a".into(),
        host: "mac,other".into(),
        port: 22,
    };
    assert!(!target.pin_name().is_writable());
}
