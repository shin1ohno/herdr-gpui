//! `sheprd_client::ssh::Error` and the `SshFailure` it classifies a closed
//! bridge by, from `error-client-ssh.ftl`.

use super::Localize;
use crate::i18n::fl;
use sheprd_client::{SshFailure, ssh::Error};

impl Localize for Error {
    fn localize(&self) -> String {
        match self {
            // keep-sorted start
            Self::Cancelled => fl!("error-client-ssh-cancelled"),
            Self::Closed => fl!("error-client-ssh-closed"),
            #[cfg(target_os = "ios")]
            Self::InProcess(error) => error.localize(),
            Self::InvalidSocket => fl!("error-client-ssh-invalid-socket"),
            Self::InvalidTarget => fl!("error-client-ssh-invalid-target"),
            // Jumps are counted from 1, as the user lists them.
            #[cfg(target_os = "ios")]
            Self::Jump { leg, failure } => {
                fl!(
                    "error-ssh-jump",
                    jump = leg.saturating_add(1),
                    failure = failure.localize()
                )
            }
            #[cfg(target_os = "ios")]
            Self::JumpLine(herdr_ssh::JumpLineError::TooLong { bytes }) => {
                fl!("error-client-ssh-jump-line-too-long", bytes = *bytes)
            }
            Self::KnownHostsUnavailable => fl!("error-client-ssh-known-hosts-unavailable"),
            Self::OutputLimit => fl!("error-client-ssh-output-limit"),
            Self::Refused(failure) => {
                fl!("error-client-ssh-refused", error = failure.localize())
            }
            #[cfg(target_os = "ios")]
            Self::RouteKeyShared { leg } => {
                fl!(
                    "error-client-ssh-route-key-shared",
                    jump = leg.saturating_add(1)
                )
            }
            #[cfg(target_os = "ios")]
            Self::RouteUnknown => fl!("error-client-ssh-route-unknown"),
            Self::Timeout => fl!("error-client-ssh-timeout"),
            Self::Unsupported => fl!("error-client-ssh-unsupported"),
            // keep-sorted end
        }
    }
}

impl Localize for SshFailure {
    fn localize(&self) -> String {
        match self {
            // keep-sorted start
            Self::Auth => fl!("error-client-ssh-failure-auth"),
            Self::HerdrMissing => fl!("error-client-ssh-failure-herdr-missing"),
            Self::HostKey => fl!("error-client-ssh-failure-host-key"),
            Self::LocalNetworkDenied => {
                if cfg!(target_os = "ios") {
                    fl!("error-client-ssh-failure-local-network-denied-ipad")
                } else {
                    fl!("error-client-ssh-failure-local-network-denied")
                }
            }
            Self::NoRoute => fl!("error-client-ssh-failure-no-route"),
            Self::Other => fl!("error-client-ssh-failure-other"),
            Self::Unreachable => fl!("error-client-ssh-failure-unreachable"),
            // keep-sorted end
        }
    }
}

/// iPad's in-process client, which could not start.
#[cfg(target_os = "ios")]
impl Localize for sheprd_client::ssh::in_process::Error {
    fn localize(&self) -> String {
        match self {
            // keep-sorted start
            Self::DeviceKey(error) => error.localize(),
            Self::ProcessUnsupported => fl!("error-client-ssh-process-unsupported"),
            Self::Ssh(error) => error.localize(),
            Self::StateDir => fl!("error-client-ssh-state-dir"),
            // keep-sorted end
        }
    }
}
