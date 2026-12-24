<p align="center">
  <img src="apps/desktop/assets/fragd-logo-light.png" alt="FRAGD logo" width="150">
</p>

# FRAGD

**File Routing Across General Devices** lightweight, open-source file sharing by Zeax.

Two devices, one six-character code, one explicit approval. No account, no cloud storage, no installer
framework, no Electron. FRAGD is a small native desktop utility with an end-to-end encrypted transfer
engine and a blind relay fallback.

```
┌──────────────────────────────┐          wss / ws signaling          ┌──────────────────────────────┐
│  FRAGD on Device A  k7m2x9   │ ◄──────────────────────────────────► │  fragd-server (self-hosted)  │
│  HTML/CSS/JS + C++ WebView   │                                      │  rendezvous + blind TCP relay│
│  C bridge + Rust engine      │ ◄──── Noise XX encrypted ──────────► │  never sees plaintext        │
└──────────────────────────────┘       direct LAN or relay path       └──────────────────────────────┘
```

## Status

This repository contains a working **desktop foundation**:

- Windows x64: built and exercised end to end (dark Inter-based UI with centered code, latest-transfer
  cards, right-click card editor, persistent device code and cards, branded taskbar/exe icon, bottom-left
  logo linking to fragd.org, native incoming-request popup, multi-file picker, folder chooser on Accept,
  direct and relay transfers, reconnect, cancellation, clean shutdown, multi-layer request rate limiting).
- Linux and macOS: the same CMake/WebView host has build paths for GTK3/WebKitGTK and WKWebView, but they
  were not compiled in the environment where this milestone was developed. CI definitions are included.
- Android and iOS: the Rust engine and relay are platform-independent and intended to be reused by thin
  native hosts (WebView + JNI / Swift bridge). Those mobile host projects are **not included in this
  milestone**; see [Platforms and mobile](#platforms-and-mobile).

No public relay service is bundled. Run `fragd-server` yourself (locally for testing, or on a small VPS
for the internet). Direct LAN transfers only need the signaling server for the initial handshake; the file
bytes go directly between devices.

## Quick start (Windows)

Prerequisites: Rust (stable), CMake 3.20+, Visual Studio 2022 C++ Build Tools, and the WebView2 Runtime
(preinstalled on current Windows 10/11).

```powershell
# 1. Build the desktop app (also builds the Rust core and stages web assets)
cmake -S apps/desktop -B build/desktop -G "Visual Studio 17 2022" -A x64
cmake --build build/desktop --config Release --parallel

# 2. Build the server and headless client
cargo build --release -p fragd-server -p fragd-cli
```

Start a relay in one terminal:

```powershell
.\target\release\fragd-server.exe --bind 127.0.0.1:8787 --relay-bind 127.0.0.1:8788
```

Start FRAGD in two more terminals (two instances need separate data folders; on two real machines just
run the app normally):

```powershell
$env:FRAGD_HOME="$PWD\tmp\alice"; $env:FRAGD_DEVICE_NAME="Alice"
.\build\desktop\Release\fragd.exe

$env:FRAGD_HOME="$PWD\tmp\bob";   $env:FRAGD_DEVICE_NAME="Bob"
.\build\desktop\Release\fragd.exe
```

1. Bob reads his six-character code and tells Alice.
2. Alice enters Bob's code, chooses files, and presses **Send**.
3. Bob gets a native FRAGD popup on his desktop (even if the app is behind another window) listing the
   sender, files and total size. He can press **Accept** or **Decline** there, or handle the request in the
   app window. Accepting always opens a native folder chooser; files go into the folder he selects.
   Nothing is written before that choice.
4. FRAGD tries a direct encrypted TCP connection first and falls back to the encrypted relay automatically.
   The transfer row shows the path as **Direct** or **Relay**.

Build output is self-contained: `build/desktop/Release/` contains `fragd.exe`, `fragd_core.dll`, and
`web/`. Copy that folder to another Windows machine to run it. Put the server on a reachable host and
point clients at it with `--server` or `FRAGD_SERVER_URL` for transfers across networks.

## Using the app

| Main screen | Incoming popup | Right-click card editor |
| --- | --- | --- |
| ![FRAGD main screen](docs/screenshots/main.png) | ![Incoming popup](docs/screenshots/popup.png) | ![Edit card](docs/screenshots/edit-card.png) |

The window has no top header, no sidebar and no connection strip. Your PC name and code are centered at the
top, the send controls sit in one rounded bar below, and completed transfers appear as large colored cards
under **Latest Transfers**. The interface uses the palette and spacing of the Lagu app: near-black
background, quiet grey borders, muted blue-grey accent, plain wording, and **Inter** bundled locally as the
default font (`web/fonts/`, SIL OFL).

- **Your code** — `"<PC name>'s Code"` in grey, the six-character code in large white Inter below it, and a
  small **Copy code** link under the send bar. The code is written to `identity.json` the first time the app
  runs and reused on every later launch, so it does not change. Deleting the data folder creates a new
  identity.
- **Send bar** — a single rounded field with the recipient code (`abc123` placeholder), a folder button that
  opens the native multi-file picker, and **Send**. The line under it shows `4 TB max per transfer`, or the
  selected file count/size, with the removable file list below.
- **Latest Transfers** — one card per PC you have completed a transfer with (up to 8, most recent first),
  stored in `shortcuts.json`. A card shows the peer's device name (learned from the handshake/request, never
  guessed), OS icon and label (Windows/Linux/macOS/Android/iOS, from the handshake), and code. Click a card
  to fill its code into the send bar.
  - Colors are chosen at random the first time a card is created.
  - Every new card uses Inter by default.
  - **Right-click a card** to open the editor: change its name, pick a color swatch or press **Random**,
    choose a font (Inter, Segoe UI, Georgia, Times New Roman, Verdana, Courier New, Trebuchet MS, Comic Sans
    MS), or remove the card. Changes are saved to `shortcuts.json` and persist across restarts.
- **Active transfers** — pending incoming requests (**Accept** / **Decline**), outgoing requests, progress,
  and failed/declined/cancelled rows appear in a compact **Transfers** section above the cards while they
  need attention. Completed rows can be dismissed with **Show folder** / **Dismiss**.
- **Rate limit** — a device can send one transfer request every five seconds. The limit is enforced in the
  sender engine, again at the relay keyed by the authenticated device code, and again at the recipient per
  peer; pending incoming requests are also capped. Trying again too soon shows "Please wait Ns before
  sending another request." No request is delivered to the other side.
- **Fixed code** — the code comes only from the local `identity.json`; it is never regenerated while that
  file exists and the relay only accepts a registration whose code derives from the signing identity.
  Switching codes is not a UI or protocol option; changing identity requires replacing the local data
  folder.
- **Logo and site link** — your light logo (folder + red arrow) is shown at the bottom-left of the app in a
  42 px button; clicking it opens `https://fragd.org` in the default browser through a native binding with a
  fixed URL. The dark logo variant is kept in `web/assets/fragd-logo-dark.png` and
  `apps/desktop/assets/fragd-logo-dark.png` for light backgrounds.
- **App/taskbar icon** — the light logo is packaged as a multi-size `fragd.ico` (16–256 px) and compiled
  into the Windows executable as resource `101`; the host also sets both `WM_SETICON` sizes on its native
  window so the taskbar, Alt+Tab and Explorer show the logo.
- **Desktop popup (Windows)** — a borderless, rounded, topmost card at the bottom-right of the active screen
  for each incoming request. It follows the supplied notification mockup: `FRAGD` wordmark top-left, a
  drawn close cross top-right, bold sender name, `code · wants to send N file(s) · size`, file rows with
  sizes, a dark **Decline** button with pink text and a steel-blue **Accept** button with dark text. It is
  a native Win32 window (no WebView), so it works even when the app is minimized or behind a full-screen
  app. Accepting opens the native folder picker first; closing the card leaves the request pending in the
  app. A background timer closes the card if the request is handled in the app window.

Things FRAGD deliberately does not do:

- It never sends files to a device that has not explicitly accepted the request.
- It never lets a remote peer choose a path on your disk. Only file names and sizes cross the wire as
  metadata; all paths are decided locally. Incoming names are confined to one sanitized path component
  inside the folder you pick.
- The desktop app never silently picks a destination: every **Accept** asks for a folder. The headless CLI
  keeps the default `Downloads/FRAGD/<sender>-<short id>/` folder for non-interactive use unless
  `--save-dir` is given.
- It does not keep a background service. Closing the window stops the popup listener and the app cleanly.

### Running a relay for the internet

For machines on different networks, run `fragd-server` on a host both sides can reach:

```sh
fragd-server \
  --bind 127.0.0.1:8787 \
  --relay-bind 0.0.0.0:8788 \
  --relay-public-host relay.example.com \
  --relay-public-port 8788
```

- Terminate TLS for WebSockets at a reverse proxy (Caddy, nginx, etc.) and expose `wss://relay.example.com/ws`
  on port 443. Forward it to `127.0.0.1:8787`. The WebSocket carries signed signaling/request metadata;
  use `wss://` on untrusted networks so file names and device codes are not readable in transit.
- Expose the relay TCP port `8788` directly (or via a TCP load balancer / `stream` block). Relay payloads
  are already Noise ciphertext; the relay only matches two TCP streams by a random one-time 256-bit token
  and copies bytes.
- `GET /healthz` returns `ok` for monitoring.
- Set `--relay-public-host` explicitly when behind a proxy. If omitted, the server advertises the host part
  of the WebSocket request's `Host` header.

For local development the defaults listen on `127.0.0.1:8787` and `127.0.0.1:8788` and the app defaults
to `ws://127.0.0.1:8787/ws`.

## Configuration

Desktop app flags (environment variables in parentheses):

| Setting | Meaning |
| --- | --- |
| `--server <url>` (`FRAGD_SERVER_URL`) | Relay signaling URL, `ws://...` or `wss://...`. Default `ws://127.0.0.1:8787/ws`. |
| `--home <dir>` (`FRAGD_HOME`) | Folder holding `identity.json`. Default `%APPDATA%\FRAGD` on Windows, `~/Library/Application Support/FRAGD` on macOS, `~/.local/share/FRAGD` on Linux. |
| `--name <name>` (`FRAGD_DEVICE_NAME`) | Friendly device name signed into transfer requests. Defaults to the hostname. |
| `FRAGD_ANNOUNCE_ADDR` | Optional extra IP address to advertise as a direct-connect candidate (for example a manually forwarded public address). |
| `FRAGD_FORCE_RELAY=1` | Skip LAN candidates and always use the encrypted relay. Useful on restrictive networks and for diagnostics. |
| `FRAGD_WEB_DIR` | Override the web interface folder (the app otherwise uses `web/` next to the executable). |
| `--debug` | Enable WebView developer tools. |

Headless client (`target/release/fragd`):

```text
fragd id   [--home DIR]
fragd recv [--home DIR] [--server URL] [--name NAME] [--save-dir DIR] [--yes]
fragd send [--home DIR] [--server URL] [--name NAME] <device-code> <file>...
```

`fragd recv` prompts before accepting unless `--yes` is passed. The CLI uses the same engine and protocol
as the desktop app, which makes it handy for scripts and diagnostics.

## Architecture

FRAGD is split along strict ownership lines so no language does another's job:

| Language | Where | Responsibility |
| --- | --- | --- |
| **Rust** | `crates/fragd-proto`, `crates/fragd-core`, `crates/fragd-server`, `crates/fragd-ffi` | Identity and keys, device codes, signed envelopes, Noise handshakes, direct/relay connection racing, streaming transfer protocol, checksums, state machine, WebSocket signaling, relay server, C ABI. |
| **C** | `native/bridge` | Stable C ABI boundary and a small thread-safe event queue. Turns asynchronous engine callbacks into pollable JSON events and owns allocation rules across the Rust/native boundary. No networking or policy. |
| **C++** | `apps/desktop` | Native host: window and system WebView, sync JSON bindings for the UI, native file/folder pickers, topmost incoming-request popup, opening the save folder, configuration/env handling. Uses the header-only `webview` library; no Electron or Node runtime. |
| **JavaScript** | `web/app.js` | UI state, input validation, rendering snapshots, file selection list, user actions, polling for change hints. Vanilla JS, no framework, no bundler, no npm dependencies. |
| **HTML** | `web/index.html` | Semantic single-screen layout: device code, send form, transfer list. |
| **CSS** | `web/styles.css` | Dark visual system following the provided mockup and the Lagu palette: bundled Inter Variable (`web/fonts/`), centered code, rounded send bar, large colored latest-transfer cards (12 muted colors, 14 px radius), compact right-click editor, flat transfer rows. No gradients, no decorative animation, no marketing copy. |

```
web/ (HTML + CSS + JS)  ──►  C++ host (WebView, dialogs)  ──►  C bridge (queue, ownership)
                                                                    │ C ABI
                                                                    ▼
                                                       Rust core (engine)
                                                       │                │
                                              direct TCP + Noise    WebSocket signaling
                                              (LAN / reachable)          │
                                              relay TCP + Noise     fragd-server
```

The Rust engine is UI-agnostic. It runs on its own thread with a small Tokio runtime and exposes an
immutable JSON snapshot plus change notifications. The C++ host polls queued notifications and exposes two
tiny bindings to JavaScript: `__hostCommand(json)` and `__hostPoll()`. The UI fetches a fresh snapshot when
notified. File dialogs and OS actions stay in C++ and are called through separate bindings.

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for decisions, failure handling and tradeoffs, and
[docs/PROTOCOL.md](docs/PROTOCOL.md) for message/frame formats.

### Why these choices

- **No Electron.** A native system WebView plus a 3 MB Rust core DLL keeps the installed footprint and
  memory use far below a bundled browser runtime. The UI is plain files served from next to the executable.
- **Rust only where it matters.** Networking, cryptography, streaming and state live in one memory-safe
  engine that can be unit tested, fuzzed and reused from headless clients, desktop hosts and future mobile
  hosts.
- **C and C++ are real, not ceremonial.** C provides the ABI/queue boundary; C++ owns native windowing and
  file pickers. The JavaScript layer never touches sockets, keys or filesystem paths except paths returned
  by native dialogs.
- **Custom slim protocol instead of WebRTC/QUIC stacks.** Signaling is a small JSON-over-WebSocket protocol;
  file bytes flow over TCP protected by Noise XX. That keeps dependencies and binary size low and makes the
  relay fallback trivial to self-host. The cost is no ICE/STUN/UPnP hole punching (see limitations).
- **No account system.** Identity is a local Ed25519 key pair; the six-character code is a fingerprint of
  that key. There is nothing to sign up for and no server-side database.

## Platforms and mobile

| Platform | Host | Status |
| --- | --- | --- |
| Windows 10/11 x64 | C++ + WebView2 | Built and tested end to end (dark native window, topmost incoming-request popup, chooser-on-Accept, direct/relay transfers, reconnect, clean exit). |
| Linux | C++ + GTK3/WebKitGTK | CMake target and platform pickers included; requires `libgtk-3-dev` and `webkit2gtk-4.1` (or `4.0`). Not built in this environment. The outgoing native popup is currently Windows-only; requests still appear in the app window. |
| macOS | C++ + WKWebView | CMake target, app bundle settings and `osascript` pickers included. Not built in this environment. The outgoing native popup is currently Windows-only. |
| Android | Planned native WebView host | Not included. Reuse the Rust engine compiled for Android ABIs and the same `web/` UI behind a thin JNI/WebView bridge. |
| iOS | Planned WKWebView host | Not included. Reuse the Rust engine as a static library/xcframework and the same `web/` UI behind a thin Swift bridge. |

The boundary is intentionally mobile-ready: the engine has no OS-GUI dependency, exposes a plain C ABI,
and the interface is responsive and expects only a few host functions (`command`, `poll`, file picker,
folder picker, open folder). A mobile host must replace the desktop pickers with platform document pickers
and keep the same explicit-accept state machine (including choosing a destination on Accept).

### Building on Linux

```sh
sudo apt-get install -y build-essential cmake pkg-config libgtk-3-dev libwebkit2gtk-4.1-dev
# Debian/Ubuntu releases that only ship WebKitGTK 4.0: install libwebkit2gtk-4.0-dev instead.
cargo build --release -p fragd-server -p fragd-cli
cmake -S apps/desktop -B build/desktop -DCMAKE_BUILD_TYPE=Release
cmake --build build/desktop --parallel
./build/desktop/fragd
```

On Linux, choose files uses `zenity` or falls back to `kdialog`; opening the received folder uses `xdg-open`.

### Building on macOS

```sh
cargo build --release -p fragd-server -p fragd-cli
cmake -S apps/desktop -B build/desktop -DCMAKE_BUILD_TYPE=Release
cmake --build build/desktop --parallel
open build/desktop/FRAGD.app
```

The picker uses `osascript`; opening a folder uses `open`.

## Security model in brief

- **Identity.** Each device generates a long-term Ed25519 key once and stores it locally with owner-only
  permissions on Unix. The public code is six base36 characters derived from BLAKE3 of the public key.
- **Registration.** The relay issues a random challenge. The device signs it with its identity key, binding
  its X25519 Noise static key. The relay checks the proof; it never learns private keys.
- **Consent.** A transfer request is a signed envelope containing sender identity, recipient code, file
  names, sizes and total size. The recipient verifies the signature, code and freshness before showing the
  request. No connection is accepted and no destination directory is touched until the local user accepts.
- **End-to-end encryption.** Files move over `Noise_XX_25519_ChaChaPoly_BLAKE2s`. Both sides prove their
  identity; each side also verifies that the peer's static key is signed by the Ed25519 identity whose
  fingerprint equals the expected six-character code. This holds on direct and relay paths.
- **Integrity.** Every file is chunked (56 KiB), encrypted per frame, hashed with BLAKE3, acknowledged file by
  file, and written to a temporary `.part` file that is renamed only after verification. Partial files are
  removed on failure or cancellation.
- **Relay blindness.** The relay only sees registration metadata and opaque signaling payloads, then pairs
  relay TCP streams by random one-time tokens and copies bytes. It has no transfer keys.
- **Bounded inputs.** Message size, file count (2,000), per-file size (1 TiB), total size (4 TiB), candidate
  count, forwarding rate, clients, relay pending streams, handshake concurrency and name length are checked.
  Remote names are reduced to sanitized basenames.
- **Anti-spam limits.** Outgoing, relay and recipient rate limits of one request per five seconds; at most 12
  pending incoming requests held for approval; 32 concurrent direct handshakes; 4,096 pending relay streams;
  10,000 registered clients by default.

Known limits are documented in [docs/SECURITY.md](docs/SECURITY.md), including the short-code trust
tradeoff, WebSocket metadata privacy, and the absence of NAT hole punching.

## Tests

```sh
cargo test --workspace
```

The suite (20 tests) covers:

- protocol signing/tamper detection, code format, relay preamble round trips;
- name sanitization and path confinement;
- Noise handshake success and rejection when the peer does not match the expected code;
- end-to-end transfers through real engine instances and a real server: direct path with consent gating,
  multi-chunk/binary/empty files, BLAKE3 verification, no partial files left behind;
- relay fallback with direct disabled;
- default per-transfer destination folders;
- persistent device code and transfer cards across restarts, real peer name/platform learned on completion,
  random initial card color, Inter default font, right-click edits (name/color/font), invalid color/font
  sanitization, card removal;
- outgoing request cooldown (a second immediate request is rejected and never reaches the recipient);
- registration proof binding: a signed hello cannot be reused for another code, another identity, or another
  nonce;
- decline, cancellation, dismissal, offline errors and invalid command notices.

`cargo clippy --workspace --all-targets` is clean.

## Repository layout

```
crates/
  fragd-proto/     shared identity rules, signatures, wire types, relay preamble
  fragd-core/      UI-agnostic transfer engine (identity, transport, WS client, state actor)
  fragd-server/    rendezvous + blind relay server binary/library
  fragd-ffi/       C ABI shared library (fragd_core.dll / .so / .dylib)
  fragd-cli/       headless `fragd` client
native/bridge/     C bridge (header + implementation, thread-safe event queue)
apps/desktop/      C++ WebView host, CMake build and assets/ (fragd.ico + logo PNGs)
web/               index.html, styles.css, app.js (no build step)
  assets/          light/dark logo PNGs + fragd.ico
  fonts/           Inter Variable woff2 files + SIL OFL license
third_party/       vendored webview + WebView2 headers and licenses
docs/              architecture, protocol, security notes, screenshots
scripts/           build helpers
.github/workflows/ CI matrix definition
```

## License

MIT © 2026 Zeax. Third-party notices are in [third_party/NOTICE.md](third_party/NOTICE.md). The bundled
Inter Variable font files in `web/fonts/` are licensed under the SIL Open Font License; see
`web/fonts/INTER-LICENSE.txt`.
