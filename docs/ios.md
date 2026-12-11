# Sheprd on iPadOS

Sheprd's GPUI app runs on iPadOS with a UIKit platform in place
of GPUI's desktop ones and a network transport in place of the local daemon
socket. This document is the design and the contract the parts are built
against.

## Bundled terminal icons

The client bundle includes the Regular, Bold, Italic, and BoldItalic faces of
SauceCodePro Nerd Font Mono. `scripts/ios/bundle.sh` copies them into `Fonts/`
and registers them through `UIAppFonts` before the first scene. The existing
font resolver can then add the family to its automatic icon fallback cascade;
ASCII keeps its selected terminal face and CJK keeps its system fallback.
An explicit `fallback = []` still opts out of the automatic icon cascade.
No system-font installation or user-font entitlement is required. Platform
examples do not carry the client's fonts. Licenses and binary hashes are in
[`assets/fonts/SauceCodePro`](../assets/fonts/SauceCodePro/PROVENANCE.md).

## Shape

- **Platform.** GPUI has no iOS platform, but `gpui::Application::with_platform`
  takes any `gpui::Platform`. The separate
  [`herdr-uikit`](https://github.com/shin1ohno/herdr-uikit) repository is that platform:
  `UIApplicationMain`, scenes as windows, a `UIView` hosting a `CAMetalLayer`,
  touch, pointer, hardware keyboard, and `UITextInput` input. Its Metal renderer
  and Core Text text system are ported from GPUI's macOS crates
  ([`NOTICE.md`](https://github.com/shin1ohno/herdr-uikit/blob/00a8dba10b49f55332f6bc875f20ad8071f2d424/NOTICE.md)).
  Sheprd builds an `IosPlatform` and hands it to `gpui::Application::with_platform` on `target_os = "ios"`, keeping it to
  register for lifecycle phases, where desktop targets call
  `gpui_platform::application()`.
- **Touch.** GPUI's core already recognizes gestures from raw `TouchEvent`s
  (`gpui-pre/src/window.rs`, `dispatch_touch_event`): taps become clicks, pans
  become scroll with momentum, and long presses and touch drags have their own
  events. The platform delivers raw touches and nothing else.
- **Daemon.** An iPad runs no Herdr daemon and cannot start processes, so it
  reaches a computer's daemon over the network. `herdr_client::connect_with_connector`
  already accepts a connector returning a `UnixStream`; on iOS the connector
  opens a remote tunnel and returns one end of `UnixStream::pair()`, with a
  thread pumping bytes between the pair and the tunnel. Framing, sessions, and
  herdr-core's JSON-RPC are unchanged.
  The tunnel is SSH to the computer, run inside the app ("SSH transport"
  below). An SSH key reaches the user's whole account, so the grant is the
  standard, explicit one: the user adds the iPad's key to `authorized_keys`.
  `sheprd-remote-control` (legacy `herdr-remote-control`) is not used for
  this client's terminal transport. Its API serves the Swift remote apps:
  chats, and terminal screens sent as styled text runs, with keys and pastes
  sent back (`docs/ios-app-plan.md`). This client draws Herdr's binary
  surface protocol and herdr-core's terminal streams, which that API does not
  carry, and SSH needs nothing on the computer beyond Remote Login and Herdr.
- **Swift remote app.** Upstream's SwiftUI app in `ios/` is also named
  Sheprd and is the companion for
  iPhone and iPad: it pairs with `herdr-remote-control` on each computer for
  chats, questions and approvals, terminal tabs, push notifications, and Live
  Activities, also over Tailscale. This client is the full Sheprd app on an iPad
  instead: the desktop's sidebar, panes, splits, and terminal rendering, over
  SSH to a computer the iPad can reach. With distinct bundle IDs, the two
  install side by side and keep their app-local state separate.

## Capabilities on iPad

| Area | iPad | Why |
| --- | --- | --- |
| Terminals, panes, tabs, workspaces | Yes | Through the tunnel |
| Sidebar, activity, chat (ACP) | Yes | Daemon state through the tunnel |
| Local daemon, starting `herdr server` or herdr-core | No | No processes on iOS |
| Git status, commit, push, PR creation (`herdr-vcs`) | No | Runs `git` |
| GitHub sign-in and PR prefetch (`herdr-github`) | Later | Device flow is HTTP only; not in the first release |
| Orchestrator dispatch, cloud machines, Teleport | No | Spawn processes or SSH |
| Updater | No | The App Store or Xcode installs the app |
| Browser tabs (`wry`) | No | Links open in Safari |
| Control socket CLI (`herdr-gpui COMMAND`) | No | No agents run on the iPad |
| Saved sign-ins (`herdr-credentials`) | Keychain | A device-only Keychain backend; no plaintext file on iOS |

Settings hides unavailable controls and pages, including search results, without
removing their saved values. See the [Settings availability audit](ios-settings.md).
Other unavailable operations never appear to succeed while doing nothing.

## Clipboard images

In a Herdr terminal pane, use ⌘V or the system Paste action to send a copied
image to the connected computer. Control-V on a remote pane takes only an
image and otherwise keeps its terminal key behavior. Images use the daemon's
temporary-file bridge, so the path inserted into the terminal belongs to the
computer running the pane. Normal paste prefers text when a copy offers both
text and an image.

UIKit clipboard access stays on the main thread. Image preparation and transfer
run in the existing ordered background queue, with the same size limits and
stale-target cancellation as desktop pastes. Image-only acquisition reads UIKit
representations directly so a text representation cannot hide a copied image.

The native clipboard regression uses a private UIKit pasteboard containing both
text and PNG data, and runs on the simulator's main thread:

```sh
source scripts/ios/lib.sh
ios_export_deployment_target
CARGO_TARGET_AARCH64_APPLE_IOS_SIM_RUNNER="$PWD/scripts/ios/sim-runner.sh" \
  cargo test --locked -p herdr-gpui --no-default-features \
  --test ios_clipboard --target aarch64-apple-ios-sim
```

## `herdr-uikit` modules

| Module | Responsibility |
| --- | --- |
| `platform` | `IosPlatform: gpui::Platform`, `UIApplicationMain`, application and scene delegate classes, pasteboard, keyboard layout and mapper, open URL, lifecycle and memory warnings |
| `window` | `IosWindow: gpui::PlatformWindow`, scene bookkeeping, `GPUIView`, touch, pointer hover and scroll, key presses, `UITextInput` |
| `renderer` | Metal renderer, instance buffers, sprite atlas, shaders (`build.rs` generates `scene.h` and stitches the shader source) |
| `text_system` | `IosTextSystem: gpui::PlatformTextSystem` over Core Text and zed-font-kit |
| `dispatcher` | `IosDispatcher: gpui::PlatformDispatcher` over GCD |
| `display`, `display_link` | `IosDisplay: gpui::PlatformDisplay` over `UIScreen`; `CADisplayLink` frame pacing |

The signatures in each module's Wave 0 skeleton are the contract between them:

- `renderer::{Context, InstanceBufferPool, Renderer}`: `Renderer::new(context,
  transparent) -> crate::Result<Renderer>`, `layer_ptr() -> *mut c_void`
  (the `CAMetalLayer`), `sprite_atlas() -> Arc<dyn PlatformAtlas>`,
  `update_drawable_size(Size<DevicePixels>)`, `update_transparency(bool)`,
  `draw(&Scene)`, `destroy()`.
- `text_system::IosTextSystem::new()`, `dispatcher::IosDispatcher::new()`.
- `display::IosDisplay::{primary(), all(), find_by_id(DisplayId)}`.
- `display_link::DisplayLink::{new(mtm, callback) -> crate::Result<_>, start(), stop()}`.
- `window::IosWindow::open(handle, params, foreground_executor,
  renderer_context, mtm) -> anyhow::Result<IosWindow>` and the scene hooks
  `window::{scene_connected, scene_disconnected, scene_activation_changed,
  active_window, window_stack}`.
- `platform::IosPlatform::new()` and `herdr_uikit::application()`.
- `window::input_target::InputTarget`: what keyboard input needs from a
  window, `dispatch(PlatformInput) -> bool`, `with_input_handler(f)`, and
  `scale_factor()`. The window implements it; text input calls it.
- `window::text_input::TextInputView`: an invisible `UIView` adopting
  `UIKeyInput` and `UITextInput` that is first responder while the focused
  element takes text, and receives hardware key presses. The window calls
  `new(mtm, target)`, `view()`, `activate()`, `deactivate()`,
  `input_handler_changed()`, and `caret_bounds_changed(bounds)`. A separate
  view keeps the text system and IME out of the drawing view, as UIKit text
  clients commonly do. A software keyboard the user hides with its own key
  stays hidden while focus moves between elements, the window resizes, or the
  app goes to the background and returns; only a gesture on a text target
  (a terminal, composer, or field calling `request_virtual_keyboard`) shows it
  again. Keyboard notifications from other apps, other windows, and inactive
  scenes do not change a window's keyboard state.

## Scenes and windows

UIKit decides when scenes exist; GPUI decides when windows open. The window
module reconciles them:

1. `UIApplicationMain` starts. The application delegate answers
   `application:configurationForConnectingSceneSession:options:` with a
   configuration whose delegate class is the platform's scene delegate.
2. The first `UIWindowScene` connects. The scene delegate calls
   `window::scene_connected`, then the platform runs GPUI's launch callback,
   whose `open_window` takes that scene.
3. A later `open_window` with no idle scene asks the system for one
   (`UIApplication.activateSceneSessionForRequest`), returns a window that is
   not yet visible, and attaches it when its scene connects.
4. A disconnected scene closes its window; the active scene's window is
   GPUI's active window.

`Info.plist` declares `UIApplicationSceneManifest` with
`UIApplicationSupportsMultipleScenes = true` and no storyboard.

On iPadOS 26, window controls can overlap the top of a window without changing
its plain safe area. The compact bar pads its content by
`herdr_uikit::window_control_insets`, the cached difference between UIKit's
horizontally corner-adapted safe area and its plain safe area. These are physical
edges, including for right-to-left text. The bar's background and the terminal
keep their full width. Layout and scene geometry changes refresh the values
before the synchronous resize frame; earlier iPadOS versions use zero.

### Going to the background

iPadOS suspends an app soon after its last scene leaves the screen and may
later end it without `applicationWillTerminate:`, so GPUI's quit callbacks
cannot be relied on to save anything. When the app as a whole reaches the
background, the platform begins a UIKit background task in
`sceneDidEnterBackground:` and holds it until GPUI's lifecycle callback for
that phase has run (`herdr_uikit::BackgroundTask`). Sheprd's callback takes
its own task and holds it, for up to two seconds in all, while two things are
written. First the open Settings window's unsaved drafts, as "Save now" writes
them (theme, then layout, then sidebar), also when a load or save was already
running. Then every `state_file::Writer` store's latest value, waited on from
the background executor: browser tabs and layouts, worktree notes, viewed
review files, overview marks, notification mutes, palette ranking, dispatch
history, and window state. Every new `Writer` registers itself, so a store
added later is covered too. The app log records one `lifecycle` line with
whether the drafts finished and how many stores synced, timed out, or were
lost because their writer ended before writing; each lost or timed-out store
also gets a warning naming its file. The stores keep running, so nothing
changes when the app returns. The quit hooks themselves are not run: they stop
the writers, reset the Settings theme preview, and close port forwards and
tunnels, none of which should happen to an app that may come back.

## SSH transport

The desktop reaches a remote Herdr by starting `ssh TARGET "/bin/sh -c
BRIDGE"`, where the bridge script runs the remote `herdr --session S
remote-client-bridge`, and by giving `ssh` one end of `UnixStream::pair()` as
its standard input and output (`herdr-client/src/ssh.rs`, `spawn_bridge`).
The client then reads the bridge's ready line and speaks the ordinary binary
protocol over the other end, with health pings because the connection is
remote. The iPad keeps all of that and replaces only the `ssh` process:

- `crates/herdr-ssh` is an SSH client on russh `=0.65.0`
  (`default-features = false`, `ring`) with one process-wide current-thread
  tokio runtime on its own thread, so no other crate sees async code. It runs
  a command on an exec channel (no PTY, no environment) whose standard streams
  are pumped to one end of a `UnixStream::pair()`. The other end is returned
  at once and the connection proceeds on the runtime, so the bridge's
  existing 15 s ready deadline bounds the whole start, as it does on the
  desktop. The crate builds on every Unix target, so its tests run on macOS
  against a private `sshd`.
- On iOS, `herdr-client`'s `spawn_bridge` uses `herdr-ssh` in place of the
  `ssh` child, and the child guard holds the SSH guard, whose drop only
  signals cancellation (it never blocks or joins). The bridge script, the
  ready handshake, and the health pings are shared with the desktop.
  Failures are not: the desktop reads `ssh`'s exit code and stderr text, so
  `herdr-ssh` reports a typed exit (`TunnelExit::Ssh(SshFailure)` for the
  SSH layer, `TunnelExit::Remote { exit_status, stderr_tail }` for the remote
  command) and the remote's stderr never decides an SSH failure class.
- **Teardown receipt.** A caller that must not start a second exec while a
  first may still run calls `Tunnel::stop` and then `Tunnel::wait_teardown`.
  `Teardown::Complete` carries a `TeardownReceipt` naming the tunnel's
  process-unique `TunnelId`, given only after the stdin forwarder has ended,
  russh's session task has been disconnected and has ended (joined, or cut
  off and seen to drop its stream; a stop or connect deadline during the
  handshake cuts the stream and still joins it rather than abandoning it), no
  signing closure runs, and the tunnel's copies of the key and pins are
  dropped. It shows nothing about the remote command. `Teardown::Unproven`
  follows a panic, or an input forwarder, handshake, session task, or
  signature that outlives its 5 s deadline. Dropping a `Tunnel` still only
  signals cancellation and gives no receipt.
- **Port forwarding.** `herdr_ssh::Forward` is the in-process
  `ssh -L 127.0.0.1:<local>:localhost:<port>`: one dedicated connection per
  forward, connected and authenticated exactly as an exec tunnel is (same
  key, pins, policy, and algorithms), that opens one client-side
  `direct-tcpip` channel per carried connection and nothing else. Its
  destination is a `forward::Destination`, which only names the host's own
  loopback (`localhost`, `127.0.0.1`, or `::1`, never resolved) and a port
  from 1 to 65535. `Forward::open` returns one end of a loopback TCP connection
  carrying the channel (its listener accepts only its own connecting
  socket); `Forward::relay` carries a `TcpStream` the caller accepted.
  At most 32 connections are carried or opening at once, and channels open
  concurrently, so a port slow to answer delays only its own request.
  russh 0.65 grants the host more window as soon as data arrives, so a
  relay always takes its channel's data and keeps at most 2 MiB the caller
  has not read; past that, only that connection is reset (RST, so the
  caller sees `ConnectionReset`, never an EOF that would make a cut-off
  response look whole), and a caller that stops reading cannot stall the
  other connections or the keepalive. With russh's own queue of up to 100
  packets of 32 KiB, one connection buffers at most about 5.2 MiB, and 32
  connections about 166 MiB.
  Failures are typed
  (`forward::Error`): `Prohibited` when the host refuses forwarding for the
  key (`restrict` without `port-forwarding`, a `permitopen` that does not
  match, or `AllowTcpForwarding no`), `PortClosed` when nothing accepts on
  the port, `Connect` when the connection never came up, and
  `ConnectionLost` when it went away later. A refused channel leaves the
  connection up; a lost one ends every carried connection. `Forward::stop`
  and `Forward::wait_teardown` give the same receipt as a tunnel. Where the
  iPad listens, and when a forward pauses, is the app's business.
  An app gets a forward through `sheprd_client::ssh::forward_connect(target)`:
  the same device key (`herdr-ssh`) and the app's own known hosts as the
  bridge; a host with no pinned key fails as `SshFailure::HostKey` before the
  Keychain is read. It blocks on the Keychain and the known hosts file, so
  call it from a worker.
- **Jump hosts and host-key aliases.** `exec_via`, `scan_via` and
  `Forward::connect_via` reach a host through one to three jump hosts, as
  `ssh -J` does: each leg's key is checked against that leg's own pins before
  anything is sent there, the device key signs at each leg as its own user,
  and a jump opens only the `direct-tcpip` channel to the next leg. A host's
  keys may be pinned under an alias (OpenSSH's `HostKeyAlias`) instead of its
  own name. `sheprd_client::ssh::set_routes` takes the app's route table: one
  `RouteSpec` per saved host (its pin name, and each jump's target and pin
  name), at most 32. A refused table is never cut short; it leaves an empty
  table, so every saved host is refused until a valid one replaces it. The
  route types exist on every Unix target; off iPadOS `set_routes` accepts any
  table and keeps nothing. The bridge, `run_ssh_command`, `exec_ssh_stream`,
  the probe and `forward_connect` resolve each target through the table:
  before the first table a target is direct under its own name; after one, a
  target it does not list is `RouteUnknown`. Resolution reads every pin under the names the
  spec carries, refuses a jump with no pin as that jump's unknown key, and
  refuses a host that shares a pinned key with one of its jumps
  (`RouteKeyShared`), so a jump cannot pose as the host; neither connects
  anything. Each fixed budget, the bridge's 15 s ready deadline and a
  command's timeout, grows by `JUMP_ALLOWANCE` (2 s) per jump. A jump's
  failure is `ssh::Error::Jump`, its leg counted from 0 and shown from 1.
  `scan_host_key_routed` and `probe_host_routed` take a whole spec, for a host
  being added; approving the scanned key pins it under the spec's pin name.
  `scan_via` ends the jumps' sessions before it returns, after a stop too.
  `jump_line` gives the line for a jump host's `authorized_keys`:
  `restrict,port-forwarding,permitopen="<host>:<port>",…` naming exactly the
  next hops.
- **The desktop `ssh` policy, kept in process:** public-key authentication
  only, never a fallback, and `partial_success` counts as failure
  (`BatchMode`); 10 s for TCP connect and key exchange (`ConnectTimeout`);
  keepalive every 15 s, 4 misses (`ServerAlive*`); every channel the server
  tries to open (agent, X11, forwarded or direct TCP/streamlocal, session)
  is rejected (`ForwardAgent`, `ForwardX11`, `ClearAllForwardings`), and the
  client never asks for remote, Unix-socket, agent, or X11 forwarding; host key
  announcements are ignored (`UpdateHostKeys=no`); no compression.
- **Algorithms** are an explicit allow-list. Key exchange
  `mlkem768x25519-sha256`, `curve25519-sha256`, `curve25519-sha256@libssh.org`
  plus `ext-info-c` and `kex-strict-c-v00@openssh.com` (Terrapin); host keys
  `ssh-ed25519`, `ecdsa-sha2-nistp256/384/521`, `rsa-sha2-512/256` (never
  SHA-1 `ssh-rsa`); ciphers `chacha20-poly1305@openssh.com`,
  `aes256-gcm@openssh.com`; MACs `hmac-sha2-512-etm`, `hmac-sha2-256-etm`.
  Host certificates are refused.
- **Targets** are parsed once at the boundary into the existing
  `Destination { user, host, port }`, which scan, trust, connect, and the
  device list all share. The user is required; IPv6 only as `[addr]:port`,
  without zone ids; host names are ASCII letters, digits, `-`, and `.`,
  lower-cased with any trailing `.` removed (non-ASCII names in punycode).
  The known-hosts name is `host` on port 22 and `[host]:port` otherwise.
  There is no `~/.ssh/config` on iPad.
- **Client key.** One P-256 key per installation, created in the Secure
  Enclave on first use, so the private key never leaves it and is never in
  the app's memory; the app signs through Security.framework, as the
  Swift app's `ios/SheprdRemote/DeviceKey.swift` does, and authenticates as
  `ecdsa-sha2-nistp256`, which macOS's `sshd` accepts. Its Keychain item is
  `kSecAttrAccessibleWhenUnlockedThisDeviceOnly`, not synchronizable, and in
  no shared access group. Lookup, creation, and replacement are serialized
  within the app, and creation reads back the stored key. Security.framework
  does not enforce uniqueness of a key's application tag, so the process-wide
  lock keeps two scenes from each creating one; a
  locked device is a transient error, never a reason to make a new key. The
  simulator and the macOS tests use a software key behind the same signer.
  The Add Device dialog shows the line to add to `~/.ssh/authorized_keys`:
  `restrict ecdsa-sha2-nistp256 AAAA… herdr-ipad-<device>`, since the bridge
  needs no PTY and no forwarding. `restrict` refuses port forwarding too, so
  a host the iPad forwards ports from needs the line without `restrict`, or
  with `port-forwarding` and a `permitopen="localhost:<port>"` added. Settings > General > This iPad shows the
  same line with Copy, and replaces the key after a two-click confirmation.
  Replacement holds the same lock: the new key is stored under a staging tag
  and read back, the old one moves to a recovery tag, the new one is promoted
  (the commit point), and the old item is deleted. Every lookup first
  recovers an interrupted move, preferring the active, then the old, then a
  staged key, so a failure before promotion keeps the old identity. Live
  tunnels stay open on the old key; new connections use the new one, and
  each computer's `authorized_keys` must be updated by hand.
- **Configuration** lives in the app container's
  `Library/Application Support/herdr/config-gpui*.toml`, alongside its
  app-owned state. Early builds' `.config/herdr` overrides are read for the
  first frame, then copied by background maintenance without replacing
  existing Library settings or deleting the originals. Migration reads are
  limited to 1 MiB per file. Legacy files that cannot be moved (conflicting,
  unparsable, or too large) stay where they are and are reported once in the
  config notice; the Library settings then start from the defaults, so later
  launches neither retry the migration nor refuse to save.
  Only those settings files move. Custom themes (`herdr/themes`,
  `ghostty/themes`) and mods (`herdr/gpui-mods`) are read from the same
  Library root, so any an early build kept under `.config` are not carried
  over; that build offered no way to add them, as the app shares no files.
  Saved sign-ins are in the Keychain, not under either root.
- **Host keys** are pinned per known-hosts name in an OpenSSH `known_hosts`
  file under `Library/Application Support`. A host with no pin is unknown;
  a host with any pin that the offered key does not match exactly is a
  changed key and is refused, whatever its type, and connections to a
  pinned host negotiate only the pinned key types. `scan_host_key` stops
  before authentication, so an unverified host never learns the user name.
  `trust_host_key` saves the exact key that was scanned and shown, inside a
  process-wide lock, after re-checking that the host gained no pin meanwhile,
  by writing a temporary file and renaming it. russh's `known_hosts` helpers
  are not used, since they treat a key of another type as unknown.
- **When the user is asked.** Only Add Device and an explicit Connect show a
  host key for approval; a reconnect that meets an unknown or changed key
  stops with the host-key failure (which needs the user) and never prompts.
  A changed key can be resolved from the device's menu, which shows the
  pinned and offered fingerprints side by side and removes the pin only on
  confirmation.
- The skip-verification list has no iPad equivalent.
- The computer needs Remote Login (sshd) enabled and Herdr installed.
- The bundle declares why it needs local network access and lists only
  `_ssh._tcp` for Bonjour discovery, as required by
  [Apple's local network privacy guidance](https://developer.apple.com/documentation/technotes/tn3179-understanding-local-network-privacy).
  Discovery uses the system DNS-SD API on iOS, including address resolution,
  instead of sending UDP multicast from the app. Permission waits and active
  queries remain cancellable and bounded on the discovery worker.
- **Host key codes** pin a computer's key out of band instead of trusting
  the first key the network offers. On the desktop, Settings > Remote
  control > Show this computer's host key reads the public keys in
  `/etc/ssh` (`%ProgramData%\ssh` on Windows) and shows them as a QR code
  and as text: `herdr-ipad://host-key?v=1&fp=<algorithm>:SHA256:<digest>`,
  one `fp` per key type, and an optional `host` hint that never chooses the
  target. It carries fingerprints only. On the iPad the code arrives through
  the `herdr-ipad` URL scheme (the Camera app opens a scanned code) or a
  paste field in Add Device. Any app or web page can open that scheme, so a
  URL code stays pending until the person confirms its hint and
  fingerprints; a pasted code is already explicit. An accepted code applies
  to one Add Device attempt and its exact target, and is dropped when the
  target changes, the dialog closes, or the attempt ends; it is never saved
  and never affects reconnects. A scanned key whose type and fingerprint
  match is saved through the same trust path, with its lock and save-time
  re-check; a mismatch shows both fingerprints and offers no Trust; an
  existing pin is never replaced. Codes over 1 KiB, with more than five key
  types, unknown versions or parameters, or noncanonical digests are
  refused. The app has no camera of its own.

## Code rules for the port

- Ported code keeps upstream's structure where it can, so later GPUI snapshots
  can be diffed in, but follows this repository's rules: no `unwrap` or
  `expect` in production, typed errors, files under 1,000 lines.
- `unsafe_code` is allowed per module or per function in FFI code only, and
  every `unsafe` block carries a `// SAFETY:` comment.
- UIKit is touched only with a `MainThreadMarker`.

## Building

`aarch64-apple-ios` is a device, `aarch64-apple-ios-sim` the simulator on an
Apple silicon Mac. The workspace depends on the public `herdr-uikit` git
repository, pinned to a commit in `Cargo.toml`; its sources are no longer a
workspace member. `bash scripts/ios/lint.sh` checks that platform from Cargo's
git checkout and the app on both iOS targets; on other targets the platform
crate is empty. A device bundle is signed for a development team with its
provisioning profile; see
[Installing on an iPad](#installing-on-an-ipad).

For platform development and the example/test recipes, clone `herdr-uikit`
beside this repository, as `../herdr-uikit`. Its standalone manifest and
lockfile build its examples and tests; Cargo cannot build a dependency's
examples through this workspace's manifest. For example:

```sh
cargo check --locked --manifest-path ../herdr-uikit/Cargo.toml --target aarch64-apple-ios-sim
bash scripts/ios/bundle.sh --manifest-path ../herdr-uikit/Cargo.toml --example hello
```

To develop both repositories together, put this local override in
`.cargo/config.toml` (git-ignored; create `.cargo/` if needed):

```toml
[patch."https://github.com/shin1ohno/herdr-uikit"]
herdr-uikit = { path = "../herdr-uikit" }
```

Cargo and the scripts read this override automatically. Use an absolute
path in the patch when working in a nested worktree. A patch changes
Cargo.lock; keep that lockfile change local, too. CI uses the pinned git
dependency without the override or a sibling clone. This repository has no checked-in
Cargo configuration: if GitHub HTTPS URLs are rewritten to SSH on your Mac,
set `CARGO_NET_GIT_FETCH_WITH_CLI=true` before an online Cargo fetch.
CI lints the resolved platform and runs the Python tooling tests; running
the platform's Rust tests in the simulator uses `just test-ios` with the
sibling clone.

## Running in the simulator

The recipes need macOS with Xcode and its iOS simulator runtime, and the two
Rust targets: `rustup target add aarch64-apple-ios aarch64-apple-ios-sim`.

| Recipe | What it does |
| --- | --- |
| `just lint-ios` | Clippy over the UIKit platform, SSH, credentials, clients, and the real app, for a device and for the simulator |
| `just ios-sim EXAMPLE [WAIT]` | Builds the example, bundles it, runs it in the simulator for `WAIT` seconds (default 5), and saves a screenshot |
| `just ios-app [WAIT]` | Builds and runs the real iPad client with desktop cloud providers disabled |
| `just test-ios` | Runs the sibling `herdr-uikit`'s tests inside the simulator, then the simulator tooling's Python tests |
| `just test-ssh /absolute/path/to/sshd /absolute/path/to/ssh-keygen` | Tests the SSH transport against its own isolated server; never uses a personal daemon |

Two examples live in the external `../herdr-uikit/examples`:

- `uikit_smoke` is UIKit alone, without GPUI or this crate's modules: a
  magenta window with a white label. When it runs and its screenshot is
  magenta, bundling, installing, launching, logging, and screenshots all work,
  so a failure in `hello` is the platform's.
- `hello` is a GPUI app on `herdr_uikit::application()`: a text line on a
  solid background and a counter that a tap increments.

`just ios-sim uikit_smoke` writes to `target/ios-sim/uikit_smoke/`:
`stdout.log`, `stderr.log` (panics and the examples' messages land here), and
`screenshot.png`. It reports whether the app was still running at the
screenshot and exits with status 4, printing the end of `stderr.log`, when it
was not. The app keeps running afterwards, so it can be used in the
simulator's window (`open -a Simulator`). A cold boot takes about a minute,
and the first launch after it up to two more while the simulator settles;
later runs take seconds.

The scripts behind the recipes are in `scripts/ios/`:

- `bundle.sh` builds an example or binary for `aarch64-apple-ios-sim` (or
  `--target aarch64-apple-ios`), assembles `NAME.app` beside the executable
  from the `Info.plist` template, and ad-hoc signs it for the simulator. A
  device bundle is signed with `--team TEAM` or `--profile PATH`; without
  either it is left unsigned and the script exits with status 3.
  Simulator executables embed private, bundle-specific Keychain entitlements
  in `__TEXT,__entitlements`; those placeholders are never used on a device.
  `--manifest-path PATH` selects an external Cargo manifest (paths are
  relative to the caller); without it, binaries build from this workspace.
  `--no-default-features` and `--features LIST` select Cargo features.
- `sim.sh` boots the simulator when it is shut down, installs and launches the
  app, waits, and takes the screenshot. It never erases, deletes, or shuts
  down a simulator; `--terminate` stops the app it launched after the
  screenshot. A running process proves nothing was drawn, so
  `--expect-color RRGGBB` (with `--min`, default 0.4) fails the run with
  status 5 unless that share of the screenshot is near the color: Sheprd's
  default dark theme fills about 99% of it with `101419`.
- `sim-runner.sh` is Cargo's runner for `aarch64-apple-ios-sim`: it starts a
  test binary with `xcrun simctl spawn`, which returns the binary's exit
  status. The binary runs outside an app bundle, so tests cannot start
  `UIApplicationMain`.
- `screenshot-color.py` reports the fraction of a screenshot's pixels near a
  color, with the standard library only:
  `python3 -I scripts/ios/screenshot-color.py target/ios-sim/uikit_smoke/screenshot.png ff00ff --min 0.5`.

The simulator is "iPad Pro 13-inch (M5)" by default, the newest runtime's when
several exist. `HERDR_IOS_SIMULATOR` picks another by name or UDID (`xcrun
simctl list devices available`). `RUST_BACKTRACE` reaches the app;
`RUST_*`, `CARGO_*`, and `HERDR_TEST_*` variables reach test binaries. The
app writes no log to stderr and has no environment filter, so `RUST_LOG`
changes nothing there: its log is the JSON-lines file under the app
container, `Library/Application Support/herdr/gpui/logs/herdr-gpui.jsonl`
(`xcrun simctl get_app_container <device> <bundle id> data` prints the
container).

## Installing on an iPad

`just ios-device` builds the real client in release mode without desktop
cloud provider features, signs it for your development team, installs it on a
connected iPad, launches it, checks that it is still running after five
seconds, and copies its log back. It needs:

- Xcode signed in to an account in the team (Xcode > Settings > Accounts).
- The iPad paired with this Mac (Xcode's Devices and Simulators window, with
  the iPad attached by USB), registered with the team (the developer
  account's Devices list), and with Developer Mode on (Settings > Privacy &
  Security > Developer Mode).
- The iPad connected, by USB or on the same network, and unlocked.
- The Rust target: `rustup target add aarch64-apple-ios`.

The team and bundle identifier are yours, so they come from the environment
or options rather than the repository:

```sh
export HERDR_IOS_TEAM=TEAMID          # your ten-character team ID
export HERDR_IOS_BUNDLE_ID=com.example.herdr-gpui
just ios-device                       # the only paired iPad
just ios-device --device "My iPad"    # by name, CoreDevice identifier, or UDID
just ios-device --dev --no-launch     # dev build, install only
```

`HERDR_IOS_DEVICE` sets the default device. Signing needs a bundle
identifier under a domain you control: the project's own `so.pen.herdr-gpui`
belongs to whoever registered it first, so signing never falls back to it,
and `device.sh` and a signing `bundle.sh` exit with status 2 until
`HERDR_IOS_BUNDLE_ID` or `--bundle-id` names one. `HERDR_IOS_BUNDLE_ID` also
sets device bundles from `bundle.sh`, examples appending `.example.NAME` to
it. Simulator bundles ignore it and keep `so.pen.herdr-gpui`, so exporting it
leaves the simulator's data container and Keychain items where they were.

The first time, no provisioning profile covers the new identifier.
`scripts/ios/provision.sh` then generates a throwaway one-file app with that
identifier and automatic signing in a temporary directory, and builds it with
`xcodebuild -allowProvisioningUpdates`. Xcode registers an explicit App ID
for the identifier with the team and downloads a development profile
for the team's registered devices into
`~/Library/Developer/Xcode/UserData/Provisioning Profiles`. When the login
keychain holds no valid development certificate for the team, Xcode may also
create one, putting its private key in the keychain; it appears under
Certificates in the developer account. Later runs find the profile and talk
to no Apple service until it expires. The App ID appears under Certificates,
Identifiers & Profiles in the developer account, where it can be removed.
Xcode is asked only when the search of installed profiles ran and found
nothing; a profile it cannot read is skipped with its reason. If a profile
for the identifier exists but predates the iPad's registration, the script
names it: delete it and run again so Xcode downloads one that lists the
iPad.

A profile qualifies when it is for iOS and has not expired, its app ID is
the exact identifier (preferred) or a wildcard covering it, it lists the
iPad's UDID, and it holds the certificate of a signing identity in the login
keychain. The bundle carries the profile as
`embedded.mobileprovision` and is signed by that identity's SHA-1 with
entitlements derived from the profile: the application and team identifiers,
`get-task-allow` as the profile grants it, and a Keychain access group
narrowed from the profile's `TEAMID.*` to the app's own `TEAMID.IDENTIFIER`.
Nothing else the profile allows is claimed. `bundle.sh --team TEAMID` or
`--profile PATH` signs a device bundle the same way without installing it; a
profile given with `--profile` that is expired or not for iOS is refused
before the build.

On first use the app asks for Local Network access, which adding and reaching
a computer on the local network needs. A denial can be reversed in Settings >
Privacy & Security > Local Network.

`scripts/ios/device.sh` behind the recipe writes to
`target/ios-device/herdr-gpui/` (`--out DIR` elsewhere): `herdr-gpui.jsonl`,
the app's log copied from
`Library/Application Support/herdr/gpui/logs/herdr-gpui.jsonl` in its data
container, and devicectl's `launch.json` and `processes.json`. It retries an
install once after CoreDevice error 3002, a dropped transfer. It exits with
status 2 for invalid options, 3 when the iPad is not ready (unreachable,
unpaired, without Developer Mode, or reporting no UDID), 4 when the app is no
longer running after `--wait` seconds, and 1 on any other failure, including
a launch or process listing that devicectl could not complete. Once the app
is installed it copies the log and prints the summary whatever the outcome;
crash reports are in Xcode's Devices and Simulators window. Relative `--app`
and `--out` paths given to `just ios-device` are relative to the directory
`just` was run from. It never uninstalls an app or erases its data, and the
only process it ends is an earlier copy of the same app, when launching.

## Choosing the remote backend

Add Device scans and pins the computer's SSH host key before authentication.
The iPad shows its public key for an explicit `authorized_keys` grant. A
computer with Herdr 1 uses the existing bridge. If only `herdr-core`/`hc` is
installed, the dialog offers to add a Herdr 2 host explicitly; it does not
install software or start a daemon while probing.

The Herdr 2 choice is saved in this client's `[devices.PROFILE]` table as
`generation = "herdr2"`, leaving Herdr's saved-host schema unchanged. Such a
device never attempts a Herdr 1 connection. Choose **New Herdr 2 terminal**
from its menu to connect through `hc connect --session SESSION` over SSH.
That explicit operation can start a missing remote core, as the core CLI
normally does. Restoring a saved tab never starts a remote daemon by itself.
Reconnect reattaches existing terminals; it does not create replacements.
Detaching closes the client's connection and leaves the remote terminals running.

Core tabs keep their exact SSH target and session with their saved layout.
Changing a host or session retires old workers and views before a terminal ID
from the new core can be used. Core connection indicators come from that
connection, without manufacturing a Herdr 1 snapshot or agent activity.

## iPad layout and shortcut style

`ipad_ui::layout()` selects iPad geometry and looks (a 300 pt sidebar, 44 pt
touch rows, theme-derived status dots). It is off in tests unless a test takes
the `ipad_layout()` guard, so desktop expectations hold. `ipad_ui::active()`
still gates behavior. The `shortcut_style` setting picks how shortcuts are
shown: `ipad` prints glyphs such as `⌘⇧P`, `herdr-prefix` prints the resolved
Herdr prefix keys. The default is `ipad` on iOS and `herdr-prefix` elsewhere.
Shortcut hints appear only once a hardware keyboard has been seen and no
software keyboard is covering more than 120 pt of the window.

Under `layout()` the sidebar, the tab strip, and the status bar take the iPad
form: a 64 pt host row, 56 pt space rows, 44 pt agent rows and footer buttons;
a 52 pt tab strip whose tabs carry a 40 pt close target that is always visible
and, with a hardware keyboard, a shortcut hint; a 2 pt frame around the focused
pane on Herdr 2 (Herdr 1 draws its own borders into the cells); and a 44 pt
status bar with the host, a keyboard button, and a Shortcuts button.
The Spaces heading/search stays above the host list, including when no hosts
are visible. Hosts retain their configured order and spaces stay under their host.
Hover-only controls have a touch replacement, and the activity bar is off by
default on iOS. On a Nord theme the iPad accent is the theme's nord8.

Under `layout()` the SSH source of Add Device is a 620 pt sheet: a 60 pt header
carries Cancel, the title, and the primary action, so the QR confirmation and
"Trust key" buttons no longer sit below the fold. The nearby-device list has
56 pt rows with a check on the highlighted one, the fields are 48 pt, and the
host key confirmation is a card with its own Cancel and Trust key. The sheet
backdrop is 66 % of the theme background. Agent chats use the reading width of
760 pt, and on iOS the default chat layout is Bubbles. A permission request is a
card with 48 pt Allow, Always allow, and Deny buttons, and the composer's attach
and send buttons are 44 pt.

Settings opens as a sheet over the main view under `layout()`, not as a second
window: iPadOS would present a second window as a second scene. The sheet hosts
the same editor as the desktop Settings window, so drafts, saving, and the
config watcher are unchanged. A header with Done closes it, and so do Escape and
a tap on the backdrop; each saves the open drafts first and then closes, and a
failed save keeps the sheet open with the error shown. The sheet is at most
1000 x 760 pt, shrinks with the window and the soft keyboard, and below 560 pt
it shows the section list first and the page second. Remote control and Cloud
devices are not shown on the iPad; their deep links open General instead.

While the soft keyboard is up, a 76 pt key band sits right above it: esc, tab,
ctrl, alt, the arrows, `| ~ / -`, Paste, and Hide. ctrl and alt latch: the next
single character becomes `ctrl-<c>` or `alt-<c>`, and the latch clears. The
band's own keystrokes do not count as evidence of a hardware keyboard. On a
Herdr 2 host the focused pane is zoomed on the client while the keyboard is up,
and a pager (dots or a one-finger swipe) pages over the panes; on a Herdr 1 host
zoom is daemon state, so the pager only moves focus. In a window narrower than
560 pt (Stage Manager, and Slide Over where iPadOS still offers it) the
sidebar column and the tab strip give way to a 52 pt top bar with a menu that
slides the sidebar over the terminal, a tab switcher, and the group menu, a
pager row, and a scrolling key row, and the terminal font is 13 px.

With the sidebar collapsed, the iPad shows a 72 pt rail: a status dot and a
short label for the host, each space (with a count badge of its blocked
agents), and each agent, in 64 x 56 pt buttons, and a bottom button that
expands the sidebar. A long press on a rail item opens a 240 pt row menu with
Open, New tab, and Open chat; the host's menu also offers Detach, which
detaches the whole host (spaces and agents have no Detach). While the rail is
showing, the tab strip starts with the focused space's name, which opens the
space picker, and the status bar names the shortcut that expands the sidebar.
The tab strip's numbered shortcut hints are not shown in the compact layout,
which has no tab strip.

Settings has a Keyboard page on the iPad (the section is not shown on desktop):
a choice between two shortcut styles, "iPad" (glyphs such as `⌘⇧P`, and the
default on iOS) and "Herdr prefix" (the host's prefix keys, such as `⌃B c`),
with a sample of each; the resolved prefix key and where it comes from ("From
the host's Herdr config" when a server profile is in use, otherwise "Herdr's
default"); a switch for using the server's keybindings, which is also in the
device menu and is disabled for local and cloud devices; and a table of the
shortcuts for the selected style. The shortcut guide's Keyboard settings
button opens this page. The `shortcut_style` setting is stored at the top level of the config file.

In the iPad shortcut style the Herdr prefix is not armed: the prefix key
reaches the terminal as an ordinary key, and prefixed custom commands cannot be
reached until the style is switched to "Herdr prefix". With the Herdr prefix
style, a prefix chord pressed while Settings is open as a sheet first saves
and closes the sheet, then runs once; a chord that arrives while that save is
still finishing is ignored.

The status bar's Shortcuts button opens a transient, touchable guide above
it. Tabs, panes, and navigation are grouped, with keys read from the active
resolved keymap and selected style; disconnected hosts omit terminal actions.
In Herdr prefix style, typing the prefix or opening the guide arms the next
key, and the guide shows the prefix once in its header and only the next key
on each row. In iPad style, opening the guide leaves ordinary typing and IME
input with the terminal. A row runs the existing command; Escape, an outside
tap, or another keystroke dismisses the guide. `run keybindings` opens
the same guide on iPad; desktop keeps its shortcut reference. The guide's
All shortcuts link retains that full reference, including operations beyond
the guide's common actions. The transient guide lists up to 32 host commands;
the full reference retains the whole list.

## Remaining platform work

The real application builds and renders in the iPad simulator. GPUI's menus
appear as native iPadOS menus (`UIMenuBuilder`; holding Command lists them
with a hardware keyboard), without Quit, Check for Updates, Toggle Full
Screen, Open Code, Open Px0, Go to Symbol, and Go to File, which cannot work
on an iPad. The text input takes the shown language's writing direction. The
renderer does not support Core Video surfaces or subpixel sprites; grayscale
text rendering remains available.

There is no app lock yet. The app opens without Face ID or the passcode, and
the device key signs without asking for user presence, so anyone holding the
unlocked iPad can use every computer that granted its key. The Swift app offers
an optional Face ID lock; an equivalent here is planned. Until then the iPad's
passcode and Auto-Lock are the only guard, and removing the iPad's line from a
computer's `authorized_keys` revokes it there.

Secure Enclave key creation, native keyboard/IME composition, trackpad
behavior, multiple scenes, and narrow multitasking layouts still need checks
on an iPad. Simulator unit tests and a successful launch do not establish
those behaviors.

Manual checks in the simulator, against a private loopback `sshd` with Herdr
1 and herdr-core, have covered adding a device with its host key confirmed,
Herdr 1 and Herdr 2 terminals over SSH (typing, detaching and reattaching,
live splits), ACP chats, long-press menus, and hiding and reshowing the
software keyboard. Adding a real computer on the network and denying and
granting Local Network access still need checks on an iPad; the private
SSH/core transport tests cover the backend separately.
