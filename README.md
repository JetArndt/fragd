<p align="center">
  <img src="apps/desktop/assets/fragd-logo-light.png" alt="FRAGD logo" width="150">
</p>

# FRAGD

**File Routing Across General Devices**. Fast, private file sharing between the PCs and phones on your
local network, by Zeax.

Open FRAGD on two devices connected to the same Wi-Fi/LAN, type one six-character code, choose files, and
let the other person accept. No account, no cloud, no public relay, no internet connection required.

```
PC A ─┐
PC B ─┼── Wi-Fi / LAN ──► embedded FRAGD relay on one device (auto-elected)
Phone ┘                      signaling + fallback relay, on your network only
                             file bytes: direct Noise-encrypted TCP when possible
```

## Downloads

[![Latest release](https://img.shields.io/github/v/release/JetArndt/fragd?style=for-the-badge&logo=github&label=release)](https://github.com/JetArndt/fragd/releases/latest)
[![Total downloads](https://img.shields.io/github/downloads/JetArndt/fragd/total?style=for-the-badge&logo=github&label=downloads)](https://github.com/JetArndt/fragd/releases)

| Package | Download |
| --- | --- |
| Windows portable | [![Download Windows portable](https://img.shields.io/github/downloads/JetArndt/fragd/v0.1.0/fragd-0.1.0-windows-portable-x64.zip?style=for-the-badge&logo=windows&label=windows%20portable)](https://github.com/JetArndt/fragd/releases/download/v0.1.0/fragd-0.1.0-windows-portable-x64.zip) |
| Windows installer | [![Download Windows installer](https://img.shields.io/github/downloads/JetArndt/fragd/v0.1.0/fragd-0.1.0-windows-setup-x64.exe?style=for-the-badge&logo=windows&label=windows%20installer)](https://github.com/JetArndt/fragd/releases/download/v0.1.0/fragd-0.1.0-windows-setup-x64.exe) |
| Debian / Ubuntu | [![Download Debian package](https://img.shields.io/github/downloads/JetArndt/fragd/v0.1.0/fragd_0.1.0_amd64.deb?style=for-the-badge&logo=debian&label=debian%20%2F%20ubuntu)](https://github.com/JetArndt/fragd/releases/download/v0.1.0/fragd_0.1.0_amd64.deb) |
| Linux AppImage | [![Download Linux AppImage](https://img.shields.io/github/downloads/JetArndt/fragd/v0.1.0/fragd-0.1.0-linux-x86_64.AppImage?style=for-the-badge&logo=linux&label=linux%20appimage)](https://github.com/JetArndt/fragd/releases/download/v0.1.0/fragd-0.1.0-linux-x86_64.AppImage) |
| Flatpak | [![Download Flatpak bundle](https://img.shields.io/github/downloads/JetArndt/fragd/v0.1.0/fragd-0.1.0-linux-x86_64.flatpak?style=for-the-badge&logo=flatpak&label=flatpak)](https://github.com/JetArndt/fragd/releases/download/v0.1.0/fragd-0.1.0-linux-x86_64.flatpak) |
| Android APK | [![Download Android APK](https://img.shields.io/github/downloads/JetArndt/fragd/v0.1.0/fragd-0.1.0-android.apk?style=for-the-badge&logo=android&label=android%20apk)](https://github.com/JetArndt/fragd/releases/download/v0.1.0/fragd-0.1.0-android.apk) |

All packages are attached to [release v0.1.0](https://github.com/JetArndt/fragd/releases/tag/v0.1.0);
SHA-256 checksums are in `SHA256SUMS.txt` on the release page.

## Status

- **Windows x64**: built and tested end to end: dark Inter UI, centered code, Latest Transfers cards,
  right-click card editor, native incoming-request popup, folder picker on Accept, LAN mode, branded
  taskbar icon, bottom-left logo linking to the GitHub repository, rate limiting.
- **Android**: native WebView host with JNI bridge into the same Rust engine, LAN mode, system document
  picker, app Downloads folder for received files. Release APK is built by GitHub Actions.
- **Linux**: `.deb`, `.AppImage` and `.flatpak` bundles built by the release workflow on Ubuntu 24.04;
  uses GTK 3 + WebKitGTK 4.1. The native desktop popup is Windows-only, so LAN requests appear in-app.
- **macOS**: CMake target and `osascript` pickers are included, but there is no packaged macOS build yet
  (requires a Mac runner and code signing). The desktop popup and taskbar icon are Windows-only.
- **iOS**: not implemented yet.

## How local mode works

There is no server to configure and nothing is exposed to the internet.

1. A FRAGD instance on the LAN asks for an existing local relay via UDP broadcast on port `8789`. If
   broadcast is blocked (common on Android and some Wi-Fi networks), it also probes port `8787` across its
   local IPv4 `/24` and recognizes a FRAGD host by its `/healthz` response (`ok fragd-relay`).
2. If no relay answers, a **PC** starts an **embedded relay** inside the app on TCP `8787` (signaling) and
   `8788` (relay) and answers discovery probes.
3. **Android phones are client-only:** they join the relay hosted by a PC on the same Wi-Fi/LAN and never
   start a second relay of their own. Open FRAGD on the PC and leave it running; the phone connects
   automatically (and keeps retrying if the PC starts later).
4. Other PCs find the relay automatically too, and every device registers its locally generated device
   code on that one relay, so PC and phone can send to each other.
5. When a transfer is accepted, file bytes try a direct encrypted TCP connection first and fall back to the
   LAN relay if needed.
6. If the host PC closes, reconnecting devices elect a new PC host automatically.

Only LAN addresses are used, and both devices must be on the same local network (same subnet for the scan
fallback). On Windows, allow FRAGD on **private networks** in the firewall prompt. A phone shows
`No FRAGD host found on this network. Open FRAGD on a PC.` while waiting for the PC host. Guest/office Wi-Fi
with client isolation can block discovery/direct traffic; in that case use manual relay mode (below) or a
network without isolation.

## Quick start (Windows, local)

Prerequisites: Rust stable, CMake 3.20+, Visual Studio 2022 C++ Build Tools, WebView2 Runtime.

```powershell
cmake -S apps/desktop -B build/desktop -G "Visual Studio 17 2022" -A x64
cmake --build build/desktop --config Release --parallel
```

Run two local instances with separate data folders (on two real PCs just run the app normally):

```powershell
$env:FRAGD_HOME="$PWD\tmp\alice"; $env:FRAGD_DEVICE_NAME="Alice"
.\build\desktop\Release\fragd.exe

$env:FRAGD_HOME="$PWD\tmp\bob"; $env:FRAGD_DEVICE_NAME="Bob"
.\build\desktop\Release\fragd.exe
```

No relay command is needed. The first window hosts the embedded LAN relay and the second discovers it.

1. Bob reads his code and tells Alice.
2. Alice enters the code, chooses files, and presses **Send**.
3. Bob gets a native popup on his desktop (and a request row in the app). **Accept** opens the folder
   chooser; files are written only after he picks a folder. **Decline** rejects the request.
4. The transfer row shows `Direct` or `Relay`; both sides save a **Latest Transfers** card with the peer's
   name and OS.

## Using the app

| Main screen | Incoming popup | Right-click card editor |
| --- | --- | --- |
| ![FRAGD main screen](docs/screenshots/main.png) | ![Incoming popup](docs/screenshots/popup.png) | ![Edit card](docs/screenshots/edit-card.png) |

- **Your code**: `"<PC name>'s Code"` and the six-character code centered at the top, with a **Copy code**
  link. Stored in `identity.json` in the data folder and never regenerated while that file exists.
- **Send bar**: recipient code field, folder button for the native multi-file picker, and **Send**.
- **Latest Transfers**: colored cards for completed transfers (up to 8, most recent first). Shows the
  peer's verified device name, OS icon/label (Windows, Linux, macOS, Android, iOS) and code. Click a card to
  fill its code. Colors are random on first creation; font is Inter by default.
- **Right-click a card** to edit its name, color (12 swatches or **Random**), font (Inter, Segoe UI,
  Georgia, Times New Roman, Verdana, Courier New, Trebuchet MS, Comic Sans MS), or remove it. Saved in
  `shortcuts.json`.
- **Incoming popup (Windows)**: borderless rounded card at the bottom-right of the screen with `FRAGD`,
  close cross, sender name, `code · wants to send N files · size`, file rows, pink-text **Decline** and
  steel-blue **Accept**. Accepting opens the folder picker. Closing the card leaves the request pending.
- **Logo**: bottom-left light logo opens `https://github.com/JetArndt/fragd` in the default browser via a
  fixed native URL. The light/dark logo sources are in `web/assets/` and `apps/desktop/assets/`; `fragd.ico`
  is compiled into the Windows executable and set on the window/taskbar.
- **Rate limit**: one transfer request every five seconds per device, enforced by the sender, the relay
  (keyed by device code) and the recipient; at most 12 unaccepted incoming requests are held.
- **No code changes**: the code is derived from the device's Ed25519 identity. The relay recomputes it on
  registration and handshakes; clients cannot choose or change a code.

### Rate limits, bounds and privacy

- 2,000 files, 1 TiB/file, 4 TiB/transfer, 1 MiB signaling payload, 60 KB frames.
- 5-second request cooldown at sender, relay and recipient; 12 pending incoming requests max.
- 32 concurrent direct handshakes, 4,096 pending relay streams, 10,000 registered clients.
- Noise XX (X25519 + ChaCha20-Poly1305 + BLAKE2s), Ed25519 identity, BLAKE3 file hashes.
- Remote file names are sanitized to a single basename; nothing is written before Accept + folder choice.

## Android

The Android app is in `platforms/android/`:

- Java `MainActivity` hosts a full-screen WebView with the same `web/` interface.
- `window.__androidHost` exposes synchronous bridge methods (`command`, `poll`, `chooseFiles`,
  `chooseFolder`, `openFolder`, `openGitHub`, `appInfo`) backed by JNI in `crates/fragd-ffi/src/android.rs`.
- **LAN mode is enabled by default and the phone is client-only:** it discovers the relay hosted by a PC on
  the same LAN (UDP broadcast plus a `/24` TCP health probe fallback) and joins it. It never hosts its own
  relay, so PC and phone always share the same signaling channel. A multicast lock is acquired for UDP
  broadcast discovery.
- **Choose files** uses Android's document picker (multi-select), copies the selection into app cache, then
  hands the local paths to the engine.
- **Accept** saves received files into the app's Downloads folder:
  `Android/data/org.fragd.app/files/Download/FRAGD`. Android scoped storage does not give raw filesystem
  paths from a folder picker, so this folder is chosen automatically; the path is shown in the app.
- Pull requests are welcome for a SAF/MediaStore-backed folder chooser and richer notification handling.

Install the APK from the latest GitHub release, or build it yourself:

```sh
# Linux/macOS with Android SDK + NDK 27.2.12479018, JDK 17, Rust Android targets, cargo-ndk
rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android
cargo install cargo-ndk
export ANDROID_NDK_HOME="$ANDROID_SDK_ROOT/ndk/27.2.12479018"
bash scripts/build-android.sh
# -> dist/fragd-0.1.0-android.apk
```

The APK is signed with the standard debug keystore so it installs directly; replace the signing config
before publishing to a store.

## Packages and releases

The GitHub Actions workflow `.github/workflows/release.yml` builds every package on a tag `v*` and attaches
them to a GitHub Release:

| Package | File | Built by |
| --- | --- | --- |
| Windows portable | `fragd-<ver>-windows-portable-x64.zip` (exe + DLL + `web/`) | `scripts/package-windows.ps1` |
| Windows installer | `fragd-<ver>-windows-setup-x64.exe` (Inno Setup) | `packaging/windows/fragd.iss` |
| Debian / Ubuntu | `fragd_<ver>_amd64.deb` | `packaging/linux/build-deb.sh` |
| Portable Linux | `fragd-<ver>-linux-x86_64.AppImage` | `packaging/linux/build-appimage.sh` |
| Flatpak bundle | `fragd-<ver>-linux-x86_64.flatpak` | `packaging/flatpak/org.fragd.FRAGD.yml` |
| Android | `fragd-<ver>-android.apk` (arm64-v8a, armeabi-v7a, x86_64) | `scripts/build-android.sh` |

Install examples:

```sh
sudo apt install ./fragd_0.1.0_amd64.deb
chmod +x fragd-0.1.0-linux-x86_64.AppImage && ./fragd-0.1.0-linux-x86_64.AppImage
flatpak install --user ./fragd-0.1.0-linux-x86_64.flatpak
adb install fragd-0.1.0-android.apk
```

Notes:
- The AppImage is portable but uses the system GTK 3 / WebKitGTK 4.1 libraries (most desktop distros
  already have them), since a system WebView is the point.
- The `.deb` depends on `libgtk-3-0`/`libgtk-3-0t64` and `libwebkit2gtk-4.1-0` (or `4.0`).
- The Flatpak uses `org.gnome.Platform//46` and bundles `zenity`/`xdg-open` from the build host for its
  folder chooser and open-folder action; network access and home filesystem access are granted in
  `finish-args` because LAN discovery and user-chosen save folders require them.
- Build Windows packages locally with `powershell -File scripts\package-windows.ps1 -Version 0.1.0`
  (requires Inno Setup 7 or 6 for the installer step).

## Manual relay mode (optional)

LAN mode is the default. The standalone relay and remote/server modes remain available for advanced setups,
tests, or networks where broadcast discovery is blocked:

```powershell
# Start a relay somewhere on the LAN
.\target\release\fragd-server.exe --bind 0.0.0.0:8787 --relay-bind 0.0.0.0:8788

# Point clients at it explicitly (this disables LAN auto-discovery)
.\build\desktop\Release\fragd.exe --server ws://192.168.1.20:8787/ws
```

For internet use, put WebSocket signaling behind TLS (Caddy/nginx → `wss://relay.example.com/ws`), expose
the relay TCP port, run as an unprivileged service, and set `--relay-public-host`/`--relay-public-port`.
See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md), [docs/PROTOCOL.md](docs/PROTOCOL.md) and
[docs/SECURITY.md](docs/SECURITY.md).

## Configuration

Desktop flags (environment variables in parentheses):

| Setting | Meaning |
| --- | --- |
| default / `--local` | LAN mode: automatic local relay discovery/hosting on UDP `8789`, TCP `8787`/`8788`. |
| `--server <url>` (`FRAGD_SERVER_URL`) | Manual relay URL (`ws://` or `wss://`); disables LAN mode. |
| `--home <dir>` (`FRAGD_HOME`) | Folder holding `identity.json` and `shortcuts.json`. Default `%APPDATA%\FRAGD`, `~/Library/Application Support/FRAGD`, `~/.local/share/FRAGD`. |
| `--name <name>` (`FRAGD_DEVICE_NAME`) | Device name shown to peers. Defaults to the hostname (or `Build.MODEL` on Android). |
| `FRAGD_ANNOUNCE_ADDR` | Extra IP address advertised as a direct-connect candidate. |
| `FRAGD_FORCE_RELAY=1` | Skip LAN candidates and always use the relay path. |
| `FRAGD_WEB_DIR` | Override the web interface folder. |
| `--debug` | Enable WebView developer tools. |

Headless client (`target/release/fragd`):

```text
fragd id   [--home DIR]
fragd recv [--home DIR] [--local | --server URL] [--name NAME] [--save-dir DIR] [--yes]
fragd send [--home DIR] [--local | --server URL] [--name NAME] <device-code> <file>...
```

Without `--server`/`FRAGD_SERVER_URL`, the CLI also uses LAN mode; `--local` forces it.

## Architecture

| Language | Where | Responsibility |
| --- | --- | --- |
| **Rust** | `crates/fragd-proto`, `fragd-core`, `fragd-server`, `fragd-ffi` | Identity, signed envelopes, Noise XX transport, file protocol, state actor, LAN discovery/embedded relay, relay server, C ABI and Android JNI. |
| **C** | `native/bridge` | Stable C ABI boundary and thread-safe event queue for the desktop host. Allocator ownership rules across the DLL boundary. |
| **C++** | `apps/desktop` | Native desktop window + system WebView, JSON bindings, file/folder pickers, topmost notification popup, icon/logo/site action, configuration and env. |
| **Java** | `platforms/android` | Android WebView host, synchronous JS bridge, system document picker, app Downloads folder, JNI calls into the Rust library, launcher icons. |
| **JavaScript** | `web/app.js` | UI state, validation, Latest Transfers cards, right-click card editor, host abstraction for desktop and Android, safe DOM rendering. |
| **HTML/CSS** | `web/index.html`, `web/styles.css` | Single-screen dark interface, Inter Variable bundled, centered code, rounded send bar, colored cards, responsive phone layout. |

```
web/ (HTML/CSS/JS + Inter + logos)
   ├─ desktop: C++ WebView host ── C bridge ── Rust core (libfragd_core) ── LAN discovery + embedded relay
   └─ Android: Java WebView + JNI ───────────── Rust core (libfragd_core.so) ── LAN discovery + embedded relay
```

`crates/fragd-core/src/local.rs` owns LAN behavior: UDP discovery probes (`FRAGD_DISCOVER_V1` on port 8789),
relay replies (`FRAGD_RELAY_V1 <ws> <relay>`), starting the embedded `fragd-server` on ports 8787/8788, and
re-election after a disconnect. `fragd-server` remains a standalone binary for manual/remote deployments.

## Security model in brief

- Local network only by default; no public server or internet dependency.
- Ed25519 identity; six-character code derived from the identity key and checked on registration, request
  envelopes and Noise handshakes.
- Noise XX (X25519, ChaCha20-Poly1305, BLAKE2s) on direct and relay paths; Ed25519-signed static key binding.
- Signed transfer requests; explicit Accept on the recipient; native folder chooser on desktop.
- No path from remote peers is trusted: filenames are sanitized and confined to the chosen folder; temp
  files are removed on failure/cancel.
- Request rate limiting (5 s) at three layers; caps for pending requests, handshakes, relay streams and
  clients.
- The desktop app icon is embedded as resource 101; the logo button opens only
  `https://github.com/JetArndt/fragd`.

Known limits (short-code collision grinding by a malicious relay, no independent audit, LAN discovery
blocked by client isolation, AppImage/Flatpak relying on system WebKitGTK, Android folder choice limited to
the app Downloads folder) are documented in [docs/SECURITY.md](docs/SECURITY.md) and
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Tests and CI

```sh
cargo test --workspace          # 21 tests
cargo clippy --workspace --all-targets -- -D warnings
```

Coverage includes protocol signing/tamper rejection, registration-proof code/identity/nonce binding,
Noise handshake wrong-code rejection, direct and relay transfers, consent gating, multi-chunk/binary/empty
files, BLAKE3 verification, decline/cancel/offline, destination folders, outgoing 5-second cooldown,
persistent device code, Latest Transfers card naming/platform/random color/Inter/edit validation/removal,
and **LAN mode with a PC hosting the embedded relay, a client-only phone-like device joining it via
discovery, bidirectional transfers, the `/healthz` scan probe, and no-host behavior**.

`.github/workflows/release.yml` builds Windows portable + installer, `.deb`, `.AppImage`, `.flatpak` and the
Android APK (arm64-v8a, armeabi-v7a, x86_64) and publishes them to the GitHub release on tag `v*`.
`.github/workflows/ci.yml` runs Rust tests/clippy and desktop builds on Windows/Linux/macOS.

## Repository layout

```
crates/                 Rust protocol, core engine, relay server, C ABI/JNI, CLI
native/bridge/          C bridge for the desktop host
apps/desktop/           C++ WebView host, CMake, fragd.ico/rc and logo PNGs
platforms/android/      Android Gradle project, Java WebView host, launcher icons
web/                    index.html, styles.css, app.js, Inter fonts, logo assets
packaging/              Windows Inno Setup, Linux .deb/AppImage scripts, Flatpak manifest, icons
scripts/                Build/package helpers (Windows, Linux, macOS, Android)
docs/                   ARCHITECTURE, PROTOCOL, SECURITY, screenshots
third_party/            vendored webview + WebView2 headers, notices
```

## License

MIT © 2026 Zeax. Third-party notices are in [third_party/NOTICE.md](third_party/NOTICE.md). The bundled
Inter Variable font files in `web/fonts/` are licensed under the SIL Open Font License; see
`web/fonts/INTER-LICENSE.txt`. Logos and branding are Zeax's own assets.
