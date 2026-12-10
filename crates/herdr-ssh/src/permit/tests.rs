//! FT-14: the jump line, byte for byte.

#![allow(clippy::unwrap_used)]

use super::*;
use crate::client_key::tests::software_key;

fn permit(text: &str) -> PermitOpen {
    PermitOpen::to(&Target::parse(text).unwrap())
}

fn set(permits: impl IntoIterator<Item = PermitOpen>) -> PermitSet {
    PermitSet::new(permits.into_iter().collect()).unwrap()
}

/// The key fields and comment of the key's own `restrict` line.
fn fields(key: &ClientKey, comment: &str) -> String {
    key.authorized_keys_line(comment)
        .strip_prefix("restrict ")
        .unwrap()
        .to_owned()
}

#[test]
fn one_entry() {
    let key = software_key(1);
    let line = key
        .jump_line("ipad", &set([permit("a@10.0.0.2:2222")]))
        .unwrap();
    assert_eq!(
        line,
        format!(
            "restrict,port-forwarding,permitopen=\"10.0.0.2:2222\" {}",
            fields(&key, "ipad")
        )
    );
    assert!(line.contains(" ecdsa-sha2-nistp256 AAAA"));
    assert!(line.ends_with(" ipad"));
}

#[test]
fn two_entries_in_sorted_order() {
    let key = software_key(1);
    let forwards = key
        .jump_line(
            "ipad",
            &set([permit("b@zeta.local"), permit("a@Alpha.Local:2200")]),
        )
        .unwrap();
    let backwards = key
        .jump_line(
            "ipad",
            &set([permit("a@alpha.local:2200"), permit("c@zeta.local:22")]),
        )
        .unwrap();
    assert_eq!(forwards, backwards);
    assert_eq!(
        forwards,
        format!(
            "restrict,port-forwarding,permitopen=\"alpha.local:2200\",permitopen=\"zeta.local:22\" {}",
            fields(&key, "ipad")
        )
    );
}

#[test]
fn ipv6_is_bracketed_and_localhost_any_is_a_second_entry() {
    let key = software_key(1);
    assert_eq!(permit("a@[::1]").as_str(), "[::1]:22");
    assert_eq!(permit("a@[FE80::1]:2200").as_str(), "[fe80::1]:2200");
    let line = key.jump_line("", &set([permit("a@[::1]:22")])).unwrap();
    assert_eq!(
        line,
        format!(
            "restrict,port-forwarding,permitopen=\"[::1]:22\" {}",
            fields(&key, "")
        )
    );
    let both = set([permit("a@box:22")]).with_localhost_any();
    assert_eq!(
        both.iter().map(PermitOpen::as_str).collect::<Vec<_>>(),
        ["box:22", "localhost:*"]
    );
    assert!(
        key.jump_line("", &both).unwrap().starts_with(
            "restrict,port-forwarding,permitopen=\"box:22\",permitopen=\"localhost:*\" "
        )
    );
}

#[test]
fn an_empty_set_is_no_set() {
    assert_eq!(PermitSet::new(BTreeSet::new()), None);
}

#[test]
fn the_comment_cannot_break_the_line() {
    let key = software_key(1);
    let line = key
        .jump_line("my iPad\nrestrict évil\r\"x\"", &set([permit("a@box")]))
        .unwrap();
    assert_eq!(line.lines().count(), 1);
    let comment = line.rsplit(' ').next().unwrap();
    assert!(comment.bytes().all(|b| b.is_ascii_graphic()), "{comment:?}");
    assert!(line.bytes().all(|b| b.is_ascii_graphic() || b == b' '));
    assert!(line.ends_with(" my-iPad-restrict-\u{2d}vil-\"x\""));
}

#[test]
fn a_host_built_by_hand_cannot_end_its_quotes() {
    let target = Target {
        user: "a".into(),
        host: "box\",command=\"x".into(),
        port: 22,
    };
    assert_eq!(PermitOpen::to(&target).as_str(), "box--command--x:22");
}

/// The comment that makes the line with `permits` exactly `bytes` long.
fn comment_for(key: &ClientKey, permits: &PermitSet, bytes: usize) -> String {
    let bare = key.jump_line("x", permits).unwrap().len();
    "x".repeat(bytes - bare + 1)
}

/// FT-14's TooLong row: the longest line is accepted and one byte more is
/// refused, whether the bytes come from the comment or from entries; `Err`
/// says which part failed.
fn too_long_row(hooks: &Hooks) -> Result<(), String> {
    let key = software_key(1);
    let permits = set([permit("a@box")]);
    let longest = comment_for(&key, &permits, JUMP_LINE_LIMIT);
    let line = key
        .jump_line_with(&longest, &permits, hooks)
        .map_err(|error| format!("refused the longest line: {error}"))?;
    if line.len() != JUMP_LINE_LIMIT {
        return Err(format!("the longest line has {} bytes", line.len()));
    }
    let over = format!("{longest}x");
    match key.jump_line_with(&over, &permits, hooks) {
        Err(JumpLineError::TooLong { bytes }) if bytes == JUMP_LINE_LIMIT + 1 => {}
        other => {
            return Err(format!(
                "accepted or misreported {} bytes: {:?}",
                JUMP_LINE_LIMIT + 1,
                other.map(|line| line.len())
            ));
        }
    }
    // Entries count toward the limit as the comment does. About 200 fit;
    // the bound keeps a missing length check from running on.
    let mut many = BTreeSet::new();
    let mut port = 1;
    while port < 1_000
        && key
            .jump_line_with(
                "ipad",
                &PermitSet::new(many.clone()).unwrap_or_else(|| permits.clone()),
                hooks,
            )
            .is_ok()
    {
        many.insert(permit(&format!("a@host-{port}.example:{port}")));
        port += 1;
    }
    let many = PermitSet::new(many).ok_or_else(|| "no entries".to_owned())?;
    match key.jump_line_with("ipad", &many, hooks) {
        Err(JumpLineError::TooLong { bytes }) if bytes > JUMP_LINE_LIMIT => Ok(()),
        other => Err(format!(
            "accepted entries past the limit: {:?}",
            other.map(|line| line.len())
        )),
    }
}

#[test]
fn a_line_over_the_limit_is_refused() {
    assert_eq!(too_long_row(&Hooks::default()), Ok(()));
    assert_eq!(
        software_key(1).jump_line("x", &set([permit("a@box")])),
        software_key(1).jump_line_with("x", &set([permit("a@box")]), &Hooks::default())
    );
}

/// FT-14's negative control: without the length check the TooLong row
/// fails, at its first over-limit line.
#[test]
fn a_missing_length_check_is_caught() {
    let hooks = Hooks {
        mutant: Some(Mutant::NoJumpLineLimit),
        ..Hooks::default()
    };
    assert_eq!(
        too_long_row(&hooks),
        Err(format!(
            "accepted or misreported {} bytes: Ok({})",
            JUMP_LINE_LIMIT + 1,
            JUMP_LINE_LIMIT + 1
        ))
    );
}
