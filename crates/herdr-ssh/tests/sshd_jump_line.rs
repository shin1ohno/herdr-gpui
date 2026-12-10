//! Explicitly opt-in: what a private OpenSSH `sshd` allows a key installed
//! with the jump line `ClientKey::jump_line` gives (plan-3 live probes L1,
//! L2 and L3: FT-16, FT-17 and FT-14b). Each answer is printed with the
//! `sshd.log` lines it produced, so the CI log records it
//! (`--show-output`).
#![cfg(all(unix, not(target_os = "ios")))]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::disallowed_methods)]

#[allow(dead_code)]
#[path = "support/jump.rs"]
mod jump;
#[allow(dead_code)]
#[path = "../../test-support/sandbox.rs"]
mod sandbox;
#[allow(dead_code)]
#[path = "../../test-support/sshd.rs"]
mod sshd;

use std::{
    collections::BTreeSet, future::Future, net::TcpListener, os::unix::net::UnixListener,
    sync::Arc, time::Duration,
};

use anyhow::{Result, ensure};
use herdr_ssh::{
    JUMP_LINE_LIMIT, JumpFailure, JumpLineError, PermitOpen, PermitSet, Target, TunnelExit,
};
use jump::{
    COMMENT, DEADLINE, jump_line, lines_after, pins_of, route, run_via, software_key, target_of,
};
use p256::ecdsa::{Signature, SigningKey, signature::Signer as _};
use russh::{
    ChannelMsg, ChannelOpenFailure,
    client::{self, AuthResult, Handle, Msg},
    keys::{HashAlg, PublicKey, PublicKeyOrCertificate, agent::AgentIdentity},
};
use sshd::Sshd;

const SEED: u8 = 51;

/// A plain russh client for the probe: it accepts the private sshd's key
/// (the key is not what this test checks) and refuses every channel the
/// server opens.
struct Probe;

impl client::Handler for Probe {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        _key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        Ok(true)
    }
}

/// Signs as `ClientKey` does, with the same P-256 key.
struct P256(SigningKey);

fn write_string(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&u32::try_from(bytes.len()).unwrap().to_be_bytes());
    out.extend_from_slice(bytes);
}

fn write_mpint(out: &mut Vec<u8>, magnitude: &[u8]) {
    let start = magnitude
        .iter()
        .position(|byte| *byte != 0)
        .unwrap_or(magnitude.len());
    let trimmed = &magnitude[start..];
    if trimmed.first().is_some_and(|byte| byte & 0x80 != 0) {
        let mut padded = vec![0];
        padded.extend_from_slice(trimmed);
        write_string(out, &padded);
    } else {
        write_string(out, trimmed);
    }
}

impl russh::Signer for P256 {
    type Error = russh::SendError;

    fn auth_sign(
        &mut self,
        _key: &AgentIdentity,
        _hash_alg: Option<HashAlg>,
        to_sign: Vec<u8>,
    ) -> impl Future<Output = Result<Vec<u8>, Self::Error>> + Send {
        let signature: Signature = self.0.sign(&to_sign);
        let r_s = signature.to_bytes();
        let (r, s) = r_s.split_at(32);
        let mut scalars = Vec::new();
        write_mpint(&mut scalars, r);
        write_mpint(&mut scalars, s);
        let mut blob = Vec::new();
        write_string(&mut blob, b"ecdsa-sha2-nistp256");
        write_string(&mut blob, &scalars);
        let mut signed = to_sign;
        write_string(&mut signed, &blob);
        async move { Ok(signed) }
    }
}

fn public_key(signing: &SigningKey) -> Result<PublicKey> {
    let sec1 = signing.verifying_key().to_sec1_point(false);
    let mut blob = Vec::new();
    write_string(&mut blob, b"ecdsa-sha2-nistp256");
    write_string(&mut blob, b"nistp256");
    write_string(&mut blob, sec1.as_bytes());
    PublicKey::from_bytes(&blob).map_err(|error| anyhow::anyhow!("{error:?}"))
}

/// Connects to `server` and authenticates with the probe key.
async fn connect(server: &Sshd) -> Result<(Handle<Probe>, AuthResult)> {
    let config = Arc::new(client::Config::default());
    let mut handle = client::connect(config, ("127.0.0.1", server.port()), Probe).await?;
    let signing = SigningKey::from_slice(&[SEED; 32]).unwrap();
    let public = public_key(&signing)?;
    let auth = handle
        .authenticate_publickey_with(Sshd::user()?, public, None, &mut P256(signing))
        .await?;
    Ok((handle, auth))
}

/// The server's reply to the last request sent on `channel`.
async fn reply(channel: &mut russh::Channel<Msg>) -> String {
    let waited = tokio::time::timeout(DEADLINE, async {
        loop {
            match channel.wait().await {
                Some(ChannelMsg::Success) => return "allowed".to_owned(),
                Some(ChannelMsg::Failure) => return "refused".to_owned(),
                Some(_) => {}
                None => return "channel closed".to_owned(),
            }
        }
    })
    .await;
    waited.unwrap_or_else(|_| "no reply".to_owned())
}

fn opened<T>(result: Result<T, russh::Error>) -> String {
    match result {
        Ok(_) => "opened".to_owned(),
        Err(russh::Error::ChannelOpenFailure(ChannelOpenFailure::AdministrativelyProhibited)) => {
            "prohibited".to_owned()
        }
        Err(russh::Error::ChannelOpenFailure(reason)) => format!("refused ({reason:?})"),
        Err(error) => format!("error ({error})"),
    }
}

/// One probe's answer and the `sshd.log` lines it produced.
struct Answers<'a> {
    server: &'a Sshd,
    seen: usize,
    answers: Vec<(String, String)>,
}

impl<'a> Answers<'a> {
    fn new(server: &'a Sshd) -> Self {
        Self {
            server,
            seen: server.log().lines().count(),
            answers: Vec::new(),
        }
    }

    async fn record(&mut self, probe: &str, answer: String) -> String {
        // sshd logs a refusal before it replies; a moment more lets the
        // lines of an accepted request land too.
        tokio::time::sleep(Duration::from_millis(200)).await;
        let lines = lines_after(self.server, self.seen);
        self.seen += lines.len();
        eprintln!("L1 {probe}: {answer}");
        for line in &lines {
            eprintln!("    sshd.log: {line}");
        }
        self.answers.push((probe.to_owned(), answer.clone()));
        answer
    }
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?)
}

fn closed_port() -> Result<u16> {
    Ok(TcpListener::bind("127.0.0.1:0")?.local_addr()?.port())
}

#[test]
#[ignore = "requires explicit HERDR_TEST_SSHD and HERDR_TEST_SSH_KEYGEN"]
fn ft16_what_the_jump_line_allows() -> Result<()> {
    let key = software_key(SEED);
    let host = Sshd::start(&key.authorized_keys_line(COMMENT), "ed25519")?;
    let listed = target_of(&host)?;
    let service = TcpListener::bind("127.0.0.1:0")?;
    let second = Target::parse(&format!(
        "{}@127.0.0.1:{}",
        Sshd::user()?,
        service.local_addr()?.port()
    ))?;
    let line = jump_line(&key, &[&listed, &second])?;
    // The answers below are this sshd's; `-V` names its version (stderr).
    let version =
        std::process::Command::new(std::env::var_os("HERDR_TEST_SSHD").unwrap_or_default())
            .arg("-V")
            .output()?;
    eprintln!(
        "L1 sshd -V: {}",
        String::from_utf8_lossy(&version.stderr).trim()
    );
    eprintln!(
        "L1 jump line options: {}",
        line.split(' ').next().unwrap_or("")
    );
    let jump = Sshd::start(&line, "ed25519")?;
    let sockets = tempfile::tempdir()?;
    let listening = sockets.path().join("s");
    let _unix = UnixListener::bind(&listening)?;
    let forwarded = sockets.path().join("forwarded");
    let unlisted = closed_port()?;
    runtime()?.block_on(async {
        let mut answers = Answers::new(&jump);
        let (handle, auth) = connect(&jump).await?;
        let auth = answers.record("publickey auth", format!("{auth:?}")).await;
        ensure!(auth.starts_with("Success"), "{auth}");

        let mut channel = handle.channel_open_session().await?;
        channel.exec(true, "true").await?;
        let answer = reply(&mut channel).await;
        let exec = answers.record("session + exec", answer).await;
        let mut channel = handle.channel_open_session().await?;
        channel
            .request_pty(true, "xterm", 80, 24, 0, 0, &[])
            .await?;
        let answer = reply(&mut channel).await;
        let pty = answers.record("pty-req", answer).await;
        let mut channel = handle.channel_open_session().await?;
        channel.agent_forward(true).await?;
        let answer = reply(&mut channel).await;
        let agent = answers.record("auth-agent-req@openssh.com", answer).await;

        let mut listed_answers = Vec::new();
        for target in [&listed, &second] {
            let answer = opened(
                handle
                    .channel_open_direct_tcpip(
                        target.host.as_str(),
                        u32::from(target.port),
                        "127.0.0.1",
                        0,
                    )
                    .await,
            );
            let probe = format!("direct-tcpip to listed {}:{}", target.host, target.port);
            listed_answers.push(answers.record(&probe, answer).await);
        }
        let answer = opened(
            handle
                .channel_open_direct_tcpip("127.0.0.1", u32::from(unlisted), "127.0.0.1", 0)
                .await,
        );
        let unlisted = answers
            .record(
                &format!("direct-tcpip to unlisted 127.0.0.1:{unlisted}"),
                answer,
            )
            .await;
        let answer = opened(
            handle
                .channel_open_direct_tcpip("localhost", 22, "127.0.0.1", 0)
                .await,
        );
        let localhost = answers.record("direct-tcpip to localhost:22", answer).await;

        let answer = match handle.tcpip_forward("127.0.0.1", 0).await {
            Ok(port) => format!("allowed (port {port})"),
            Err(error) => format!("refused ({error})"),
        };
        answers.record("tcpip-forward 127.0.0.1 0", answer).await;
        let answer = match handle
            .streamlocal_forward(forwarded.display().to_string())
            .await
        {
            // sshd binds the socket before it answers.
            Ok(()) => format!("allowed (socket file exists: {})", forwarded.exists()),
            Err(error) => format!("refused ({error})"),
        };
        answers
            .record(
                "streamlocal-forward@openssh.com <sandbox>/forwarded",
                answer,
            )
            .await;
        let answer = opened(
            handle
                .channel_open_direct_streamlocal(listening.display().to_string())
                .await,
        );
        answers
            .record(
                "direct-streamlocal@openssh.com <sandbox>/s (listening)",
                answer,
            )
            .await;

        // The rows the plan fixes; the others are recorded.
        ensure!(exec == "allowed", "exec: {exec}");
        ensure!(pty == "refused", "pty-req: {pty}");
        ensure!(agent == "refused", "agent: {agent}");
        ensure!(
            listed_answers.iter().all(|answer| answer == "opened"),
            "{listed_answers:?}"
        );
        ensure!(unlisted == "prohibited", "unlisted: {unlisted}");
        ensure!(localhost == "prohibited", "localhost:22: {localhost}");
        Ok::<(), anyhow::Error>(())
    })?;

    // The sentinel fixture: `permitlisten="none"` appended to the options.
    let (options, rest) = line.split_once(' ').unwrap();
    let sentinel = format!("{options},permitlisten=\"none\" {rest}");
    let guarded = Sshd::start(&sentinel, "ed25519")?;
    runtime()?.block_on(async {
        let mut answers = Answers::new(&guarded);
        let (handle, auth) = connect(&guarded).await?;
        answers
            .record("sentinel: publickey auth", format!("{auth:?}"))
            .await;
        let answer = match handle.tcpip_forward("127.0.0.1", 0).await {
            Ok(port) => format!("allowed (port {port})"),
            Err(error) => format!("refused ({error})"),
        };
        answers
            .record("sentinel: tcpip-forward 127.0.0.1 0", answer)
            .await;
        Ok::<(), anyhow::Error>(())
    })?;
    Ok(())
}

#[test]
#[ignore = "requires explicit HERDR_TEST_SSHD and HERDR_TEST_SSH_KEYGEN"]
fn ft17_an_older_restrict_line_above_wins() -> Result<()> {
    let key = software_key(52);
    let host = Sshd::start(&key.authorized_keys_line(COMMENT), "ed25519")?;
    let target = target_of(&host)?;
    let pins = pins_of(&target)?;
    let new_line = jump_line(&key, &[&target])?;
    let old_line = key.authorized_keys_line(COMMENT);

    let jump = Sshd::start(&format!("{old_line}\n{new_line}"), "ed25519")?;
    let (_, exit) = run_via(&route(&[&target_of(&jump)?])?, &target, &key, &pins, "true")?;
    eprintln!("L2 restrict line above the jump line: {exit:?}");
    for line in jump.log().lines() {
        eprintln!("    sshd.log: {line}");
    }
    ensure!(
        exit == Some(TunnelExit::Jump {
            leg: 0,
            failure: JumpFailure::Prohibited
        }),
        "{exit:?}"
    );

    // Recorded, not asserted: the jump line above the old one.
    let swapped = Sshd::start(&format!("{new_line}\n{old_line}"), "ed25519")?;
    let (_, exit) = run_via(
        &route(&[&target_of(&swapped)?])?,
        &target,
        &key,
        &pins,
        "true",
    )?;
    eprintln!("L2 jump line above the restrict line: {exit:?}");
    Ok(())
}

#[test]
#[ignore = "requires explicit HERDR_TEST_SSHD and HERDR_TEST_SSH_KEYGEN"]
fn ft14b_the_longest_accepted_line_authenticates() -> Result<()> {
    let key = software_key(53);
    let host = Sshd::start(&key.authorized_keys_line(COMMENT), "ed25519")?;
    let target = target_of(&host)?;
    // Pad with entries (198.18.0.0/15, never routed) until one more would
    // pass the limit. About 200 fit; the bound keeps a missing length check
    // from running on.
    let mut set = BTreeSet::from([PermitOpen::to(&target)]);
    let mut line = key.jump_line(COMMENT, &PermitSet::new(set.clone()).unwrap())?;
    let mut refused = false;
    for n in 0u32..1_000 {
        let pad = Target::parse(&format!(
            "u@198.18.{}.{}:{}",
            n / 256 % 256,
            n % 256,
            10_000 + n % 50_000
        ))?;
        let mut more = set.clone();
        more.insert(PermitOpen::to(&pad));
        match key.jump_line(COMMENT, &PermitSet::new(more.clone()).unwrap()) {
            Ok(longer) => {
                set = more;
                line = longer;
            }
            Err(JumpLineError::TooLong { bytes }) => {
                eprintln!(
                    "L3 FT-14b: {} entries give {} bytes; one more gives {bytes}",
                    set.len(),
                    line.len()
                );
                refused = true;
                break;
            }
        }
    }
    ensure!(refused, "jump_line accepted {} bytes", line.len());
    ensure!(
        line.len() <= JUMP_LINE_LIMIT && line.len() + 40 > JUMP_LINE_LIMIT,
        "{}",
        line.len()
    );
    let jump = Sshd::start(&line, "ed25519")?;
    let (output, exit) = run_via(
        &route(&[&target_of(&jump)?])?,
        &target,
        &key,
        &pins_of(&target)?,
        "printf longest",
    )?;
    ensure!(output == b"longest", "{exit:?}\n{}", jump.log());
    // L3's record: J accepted the key from the longest line.
    for line in jump
        .log()
        .lines()
        .filter(|line| line.contains("Accepted publickey") || line.contains("Accepted key"))
    {
        eprintln!("L3 FT-14b J sshd.log: {line}");
    }
    Ok(())
}
