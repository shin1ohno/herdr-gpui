use super::*;

mod probe;

const EVERY_FAILURE: &[Failure] = &[
    Failure::HostKeyUnknown,
    Failure::HostKeyChanged,
    Failure::Auth,
    Failure::Unreachable,
    Failure::Timeout,
    Failure::Protocol,
    Failure::Cancelled,
];

#[test]
fn a_remote_exit_status_cannot_wrap_to_success() {
    assert!(remote_status(Some(0)).success());
    assert_eq!(remote_status(Some(127)).code(), Some(127));
    assert_eq!(remote_status(Some(255)).code(), Some(255));
    for code in [256, 65536, u32::MAX] {
        assert!(!remote_status(Some(code)).success());
        assert_eq!(remote_status(Some(code)).code(), Some(255));
    }
    assert!(!remote_status(None).success());
    assert_eq!(remote_status(None).code(), None);
}

#[test]
fn an_unknown_or_changed_host_key_needs_the_user() {
    for failure in [Failure::HostKeyUnknown, Failure::HostKeyChanged] {
        let class = ssh_failure(failure);
        assert_eq!(class, SshFailure::HostKey, "{failure:?}");
        // The endpoint backs off to its longest delay and never prompts.
        assert!(class.needs_user(), "{failure:?}");
        assert_eq!(exit_failure(&TunnelExit::Ssh(failure)), SshFailure::HostKey);
    }
}

#[test]
fn ssh_layer_failures_map_to_their_desktop_classes() {
    assert_eq!(ssh_failure(Failure::Auth), SshFailure::Auth);
    assert!(ssh_failure(Failure::Auth).needs_user());
    assert_eq!(ssh_failure(Failure::Unreachable), SshFailure::Unreachable);
    assert_eq!(ssh_failure(Failure::Timeout), SshFailure::Unreachable);
    assert_eq!(ssh_failure(Failure::Protocol), SshFailure::Other);
    assert_eq!(ssh_failure(Failure::Cancelled), SshFailure::Other);
    // Only the host key and authentication stop the reconnect loop.
    for &failure in EVERY_FAILURE {
        let needs_user = matches!(
            failure,
            Failure::HostKeyUnknown | Failure::HostKeyChanged | Failure::Auth
        );
        assert_eq!(ssh_failure(failure).needs_user(), needs_user, "{failure:?}");
    }
}

#[test]
fn remote_stderr_never_names_an_ssh_class() {
    // What a desktop `ssh` prints for these classes, written by the remote
    // program instead and exiting as `ssh` itself would.
    for stderr in [
        &b"Host key verification failed.\n"[..],
        b"@@@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @@@\n",
        b"Permission denied (publickey).\n",
        b"Too many authentication failures\n",
        b"ssh: connect to host 10.0.0.2 port 22: No route to host\n",
    ] {
        for exit_status in [Some(255), Some(1), None] {
            let exit = TunnelExit::Remote {
                exit_status,
                stderr_tail: stderr.to_vec(),
            };
            assert_eq!(exit_failure(&exit), SshFailure::Other, "{exit:?}");
        }
    }
}

#[test]
fn a_bridge_script_without_herdr_exits_127() {
    let exit = TunnelExit::Remote {
        exit_status: Some(127),
        stderr_tail: b"Host key verification failed.\n".to_vec(),
    };
    assert_eq!(exit_failure(&exit), SshFailure::HerdrMissing);
    let exit = TunnelExit::Remote {
        exit_status: Some(0),
        stderr_tail: Vec::new(),
    };
    assert_eq!(exit_failure(&exit), SshFailure::Other);
}

#[test]
fn host_key_algorithms_read_as_ssh_keygen_types() {
    assert_eq!(key_kind("ssh-ed25519"), Some(("ED25519", 256)));
    assert_eq!(key_kind("ecdsa-sha2-nistp256"), Some(("ECDSA", 256)));
    assert_eq!(key_kind("ecdsa-sha2-nistp384"), Some(("ECDSA", 384)));
    assert_eq!(key_kind("ecdsa-sha2-nistp521"), Some(("ECDSA", 521)));
    for rsa in ["ssh-rsa", "rsa-sha2-256", "rsa-sha2-512"] {
        assert_eq!(key_kind(rsa), Some(("RSA", 0)), "{rsa}");
    }
    assert_eq!(key_kind("ssh-dss"), None);
    assert_eq!(key_kind(""), None);
}

#[test]
fn the_key_comment_is_one_safe_word() {
    assert_eq!(key_comment("Shins-iPad"), "herdr-ipad-Shins-iPad");
    assert_eq!(key_comment("Shins-iPad.local"), "herdr-ipad-Shins-iPad");
    assert_eq!(key_comment("Shin's iPad Pro"), "herdr-ipad-Shin-s-iPad-Pro");
    assert_eq!(key_comment("  iPad  "), "herdr-ipad-iPad");
    assert_eq!(key_comment("イパッド"), "herdr-ipad");
    assert_eq!(key_comment(""), "herdr-ipad");
    assert_eq!(key_comment("a\nb\tc"), "herdr-ipad-a-b-c");
    let long = key_comment(&"x".repeat(200));
    assert_eq!(long, format!("herdr-ipad-{}", "x".repeat(NAME_LIMIT)));
    for comment in [key_comment("a b"), key_comment("\u{0}")] {
        assert!(
            comment
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_')),
            "{comment}"
        );
    }
}

const EVERY_JUMP_FAILURE: &[JumpFailure] = &[
    JumpFailure::ChannelRefused,
    JumpFailure::ChannelTimeout,
    JumpFailure::NextUnreachable,
    JumpFailure::Prohibited,
];

/// FT-23: a tunnel that failed at a jump reports the route's own error, with
/// the same leg and class, never a destination's `Refused`.
#[test]
fn a_jump_exit_is_the_routes_own_error_with_its_leg_and_class() {
    let failures = EVERY_FAILURE
        .iter()
        .map(|failure| JumpFailure::Session(*failure))
        .chain(EVERY_JUMP_FAILURE.iter().copied());
    for failure in failures {
        for leg in 0..3 {
            let exit = TunnelExit::Jump { leg, failure };
            assert!(
                matches!(
                    exit_error(&exit),
                    Error::Jump { leg: seen, failure: class } if seen == leg && class == failure
                ),
                "{exit:?}"
            );
        }
    }
    // Every other end keeps the class it had.
    for &failure in EVERY_FAILURE {
        let exit = TunnelExit::Ssh(failure);
        assert!(
            matches!(exit_error(&exit), Error::Refused(class) if class == ssh_failure(failure)),
            "{exit:?}"
        );
    }
    let exit = TunnelExit::Remote {
        exit_status: Some(127),
        stderr_tail: Vec::new(),
    };
    assert!(matches!(
        exit_error(&exit),
        Error::Refused(SshFailure::HerdrMissing)
    ));
}

/// Where only a class fits, a jump's own session reads as any host's, and
/// its channel classes as no SSH class.
#[test]
fn a_jump_failure_reads_as_its_session_or_as_other() {
    for failure in EVERY_FAILURE {
        let exit = TunnelExit::Jump {
            leg: 0,
            failure: JumpFailure::Session(*failure),
        };
        assert_eq!(exit_failure(&exit), ssh_failure(*failure), "{exit:?}");
    }
    for &failure in EVERY_JUMP_FAILURE {
        let exit = TunnelExit::Jump { leg: 2, failure };
        assert_eq!(exit_failure(&exit), SshFailure::Other, "{exit:?}");
    }
}

/// C2.9: a jump's error retries as its class would; a route refused before
/// any connection needs the user; a jump line too long is the caller's input.
#[test]
fn route_errors_report_their_kinds() {
    use std::io::ErrorKind;
    let jump = |failure| Error::Jump { leg: 1, failure };
    assert_eq!(
        jump(JumpFailure::Session(Failure::Auth)).kind(),
        ErrorKind::PermissionDenied
    );
    assert_eq!(
        jump(JumpFailure::Session(Failure::Unreachable)).kind(),
        ErrorKind::NotConnected
    );
    assert_eq!(
        jump(JumpFailure::Prohibited).kind(),
        Error::Refused(SshFailure::Other).kind()
    );
    assert_eq!(
        Error::RouteKeyShared { leg: 0 }.kind(),
        ErrorKind::PermissionDenied
    );
    assert_eq!(Error::RouteUnknown.kind(), ErrorKind::PermissionDenied);
    assert_eq!(
        Error::JumpLine(herdr_ssh::JumpLineError::TooLong { bytes: 8192 }).kind(),
        ErrorKind::InvalidInput
    );
    // Users count jumps from 1.
    let shown = jump(JumpFailure::Prohibited).to_string();
    assert!(shown.starts_with("jump host 2 "), "{shown}");
    let shown = Error::RouteKeyShared { leg: usize::MAX }.to_string();
    assert!(shown.contains(&usize::MAX.to_string()), "{shown}");
}
