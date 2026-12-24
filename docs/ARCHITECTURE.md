# Architecture

## Goals and non-goals

FRAGD's goal is narrow: move files between two devices after the recipient explicitly accepts, with as
little UI and infrastructure as possible, without weakening the cryptography for convenience.

Non-goals for this milestone:

- contacts, chat, clipboard sync, folders-as-a-service, accounts or cloud storage;
- a hosted public relay service;
- an iOS host app (Android is implemented in `platforms/android`; iOS can reuse the same C ABI/UI later);
- resumable transfers, compression, deduplication, multi-source downloads;
- full internet NAT traversal (ICE/STUN/UPnP). LAN mode needs none of it.

## Local LAN mode (default)

The desktop app and the Android app default to LAN-only operation (`EngineConfig.local = true`):

1. `crates/fragd-core/src/local.rs` sends `FRAGD_DISCOVER_V1` UDP probes to the limited broadcast address,
   every interface broadcast address and `127.0.0.1` on port `8789`.
2. An instance that hosts the LAN relay answers `FRAGD_RELAY_V1 8787 8788`; clients connect their
   WebSocket client to `ws://<responder-ip>:8787/ws`.
3. If no UDP reply arrives (broadcast filtered by Wi-Fi, Android power saving or switches), the engine
   scans its local IPv4 `/24` for TCP `8787` and identifies a FRAGD host through `/healthz`
   (`ok fragd-relay`). Interfaces come from `if_addrs` plus a UDP route lookup so Android still finds its
   Wi-Fi address when interface enumeration is restricted.
4. If no relay answers and the device may host (`EngineConfig.local_allow_host`, true on desktop and CLI,
   false on Android), the engine starts `fragd-server` in-process on `0.0.0.0:8787` / `0.0.0.0:8788`,
   binds the UDP responder on `8789`, and uses `ws://127.0.0.1:8787/ws` itself.
5. Binding 8787/8788 fails if another instance won the race; the loser probes discovery and the subnet
   scan, then joins the winner. If the host disappears, every reconnecting engine drops its local host
   state and discovery/election runs again.
6. The server advertises its relay host from the WebSocket `Host` header, so a client that reached the host
   at `192.168.1.20:8787` is told to use `192.168.1.20:8788` for relay fallback. Direct connections use the
   normal LAN candidates first.
7. The embedded relay is the same authenticated `fragd-server` (registration signatures, five-second
   request cooldown, client/relay caps). It is reachable only on the local network interfaces; nothing is
   port-forwarded or registered publicly.

Android uses the identical Rust local mode with `local_allow_host = false`, so a phone always joins the
relay hosted by a PC on the same network instead of creating a separate relay; when no PC host exists it
reports `No FRAGD host found on this network. Open FRAGD on a PC.` and keeps retrying. Java acquires a
`WifiManager.MulticastLock` so UDP broadcast discovery works, and declares `INTERNET`,
`ACCESS_NETWORK_STATE`, `ACCESS_WIFI_STATE` and `CHANGE_WIFI_MULTICAST_STATE` permissions. A manually
configured `--server`/`FRAGD_SERVER_URL` still selects the original remote-relay mode.

## Component layout

```
┌─────────────────────────────────────────────────────────────────────────────┐
│ apps/desktop (C++17)                                                        │
│  webview window · sync JSON bindings · native file/folder dialogs · env     │
└───────────────┬─────────────────────────────────────────────────────────────┘
                │ C calls (fragd_bridge.h)
┌───────────────▼─────────────────────────────────────────────────────────────┐
│ native/bridge (C11)                                                         │
│  fixed C ABI wrapper · thread-safe event queue · allocator ownership rules  │
└───────────────┬─────────────────────────────────────────────────────────────┘
                │ C ABI (fragd_ffi.h ↔ crates/fragd-ffi)
┌───────────────▼─────────────────────────────────────────────────────────────┐
│ crates/fragd-core (Rust)                                                    │
│  identity · Noise transport · file protocol · WS client · actor/state       │
└───────┬───────────────────────────────┬─────────────────────────────────────┘
        │ direct TCP (Noise XX)         │ WebSocket signaling (JSON)
        │ relay TCP  (Noise XX)         │
        ▼                               ▼
   peer device                    crates/fragd-server
                                  registration + signal routing + blind relay
```

`crates/fragd-proto` is the shared source of truth for identity derivation, signature contexts, request
envelopes, signaling/relay wire types and limits. Both the core and the server depend on it; neither
depends on the other.

Snapshots delivered to the UI contain `device` (code, name, paths), `connection`, `transfers`, `shortcuts`
and `notice`. Shortcuts are the **Latest Transfers** cards: each completed transfer upserts the peer's
code, verified device name, OS platform, random color, font and last-used time, persisted in the data
folder and exposed in the snapshot as `shortcuts`.

Android adds `platforms/android`: a Java `MainActivity` with a full-screen WebView, a synchronous
`@JavascriptInterface` object (`__androidHost`) for command/poll/file-picker/folder/link methods, and JNI
entry points in `crates/fragd-ffi/src/android.rs` that drive the same `EngineHandle`. `scripts/build-android.sh`
cross-compiles `libfragd_core.so` for arm64-v8a, armeabi-v7a and x86_64 with `cargo-ndk`, Gradle syncs `web/`
into `assets/web`, and the release APK is assembled and signed with the debug keystore for direct installs.
Android scoped storage has no raw path from a SAF folder picker, so Accept saves to the app-specific
`Android/data/org.fragd.app/files/Download/FRAGD` folder; selected files are copied to app cache before send.

`web/` is static HTML, CSS and JavaScript. There is no Node.js, npm, bundler, transpiler or UI framework in
the runtime or build path.

## Language responsibilities

### Rust — engine and server

The Rust core owns all security-relevant and stateful behavior:

- loading/generating the device identity and deriving its public code;
- signing and verifying transfer requests and registration challenges;
- maintaining the WebSocket signaling connection and exponential reconnect backoff;
- the transfer state machine (waiting, incoming, connecting, transferring, terminal states);
- binding the direct listener only after local acceptance, advertising candidates, and racing the LAN path
  against the relay path;
- Noise XX handshakes, identity binding verification, chunk encryption/decryption, BLAKE3 verification,
  temporary files and cleanup;
- producing immutable JSON snapshots for any frontend.

It runs on a dedicated OS thread with a two-worker Tokio runtime. The engine is purely a library; it has no
windowing or OS file-dialog code. The headless `fragd` CLI drives the same `EngineHandle` public API.

### C — native bridge

`native/bridge` is compiled into the desktop executable and is intentionally tiny:

- `fragd_bridge.c` implements a mutex-protected linked-list queue of engine change notifications. The core
  may publish from its own thread while the UI polls from the main thread.
- The queue is bounded (4,096 hints); overflow drops the oldest hint, which is safe because events are only
  invalidation signals and snapshots are authoritative.
- It normalizes memory ownership: the Rust library allocates replies with its allocator, C copies them to C
  memory, and all strings crossing `fragd_bridge_*` are released with `fragd_bridge_free_string` (plain
  `free`). This avoids mismatched allocators across DLL boundaries (important on Windows).
- `fragd_bridge_pending_requests` exposes a compact TAB/newline record of every incoming request waiting for
  approval. Sender/file names cannot contain control characters, so the record format is unambiguous. The
  native popup uses this without parsing JSON or depending on the WebView.
- The header `fragd_ffi.h` declares the C ABI of the Rust library; `fragd_bridge.h` is the only header the
  C++ host uses.

No protocol, crypto or policy runs in C.

### C++ — desktop host

`apps/desktop/src/main.cpp` owns everything platform-specific except the engine:

- creating the native window and system WebView through the vendored header-only `webview` library
  (WebView2/Edge on Windows, WebKitGTK on Linux, WKWebView on macOS);
- parsing command-line options and environment variables, assembling the engine config JSON;
- exposing synchronous bindings to the page: command dispatch, event polling, file picker, folder picker,
  opening a folder in the OS file manager, and app info;
- native dialogs: `GetOpenFileNameW` and `IFileOpenDialog` on Windows, `osascript` on macOS,
  `zenity`/`kdialog` on Linux;
- the Windows incoming-request popup: a monitor thread polls `fragd_bridge_pending_requests` every ~250 ms,
  creates a small topmost dark Win32 window at the bottom-right of the work area, and sends the approval
  (`respond_request` with the folder chosen in `IFileOpenDialog`) through the bridge. The popup is a plain
  native window (no WebView, no toast SDK, no network) styled like the supplied notification mockup:
  borderless rounded card with a drawn `FRAGD` wordmark and close cross, bold sender name,
  `code · wants to send N files · size`, up to four file rows plus an overflow row, a dark Decline button
  with pink text and a steel-blue Accept button with dark text. Corner rounding uses a window region (so it
  works on Windows 10) plus the DWM corner preference; the background is draggable. A 400 ms timer closes it
  if the request is handled in the app window. Closing it with the cross leaves the request pending and does
  not re-prompt;
- the window/taskbar icon: `assets/fragd.rc` compiles the multi-size light-logo `fragd.ico` as resource 101
  into the executable, and `apply_window_icon` sends both `WM_SETICON` sizes to the WebView window;
- `__hostOpenGitHub` opens the fixed URL `https://github.com/JetArndt/fragd` with the OS default browser.
  The page cannot pass an arbitrary URL to the host; Android exposes the equivalent `openGitHub` method;
- locating `web/` next to the executable (or via `FRAGD_WEB_DIR` / build-time source path) and navigating
  the WebView to its `file://` URL.

It contains no networking, cryptography or transfer logic. C++ was chosen over C for the host because the
`webview` API and modern platform dialog APIs are C++-oriented; C remains the narrow ABI boundary.

### JavaScript, HTML, CSS — interface

- `app.js` keeps no authoritative transfer state. It applies the latest engine snapshot, renders transfers
  with keyed DOM updates (so a progress tick on one row does not destroy buttons on another), manages the
  local file-selection list, validates the recipient code, and sends commands. It polls change hints every
  90 ms, and only calls `get_state` when the queue is non-empty. Accepting always calls the native folder
  picker first and only sends `respond_request` with the chosen `save_dir`; cancelling the picker leaves the
  request pending.
- All remote-supplied text (sender names, file names, error strings, paths) is escaped before insertion into
  templates; progress text uses `textContent`. A malicious sender cannot inject markup into the recipient's
  UI through a file name.
- `index.html` follows the supplied mockup: no header, no sidebar. The hero centers `"<PC name>'s Code"`
  and the code, with one rounded send bar below (recipient code input, folder-icon file picker, Send) and a
  note line (`4 TB max per transfer` or file summary) plus a small Copy code link. Active transfers appear
  in a compact section only while present. **Latest Transfers** is a left-aligned grid of large colored
  cards; a fixed `Copyright Zeax, ORG.` sits bottom-right and a 42 px light-logo button sits bottom-left
  (clicking it calls `__hostOpenGitHub`). The right-click editor is a fixed popover with a live preview,
  name input, 12 color swatches plus Random, eight font options, Remove, Cancel and Save.
- `styles.css` follows the mockup palette and the user's Lagu app tokens: `#0c0c0c` background, `#1a1a1a`
  fields, `#262626`/`#333333` borders, `#e7e7e7` text, `#9c9c9c`/`#6d6d6d` secondary text, `#7d97b8`
  accent with `#9db6d2` hover and `rgba(125,151,184,.16)` focus rings. Cards are 300×196 px, 14 px radius,
  centered white name / OS+icon / code, with 12 muted colors. There are no gradients, no decorative
  animations and no text-transform headings. Controls only change background/border color on hover/focus;
  progress bars update by width without animation.
- `web/fonts/` bundles Inter Variable (latin and latin-ext woff2, SIL OFL) from the `@fontsource-variable`
  package in the Lagu workspace; the whole UI uses Inter by default, and each card may override its font
  with one of the static font stacks in `app.js`.
- Card markup, preview and editor values are escaped (`escapeHtml`) or validated (hex color regex, font key
  from a fixed map, OS label from a fixed switch); remote names/codes cannot inject attributes or CSS.
  Right-clicking a card opens the editor at the pointer; clicking outside, pressing Escape, scrolling or
  resizing closes it. Saving sends `update_shortcut` to the engine; the UI never persists card edits itself.

## Identity and device codes

- The local identity file stores an Ed25519 private key and an X25519 private key (Noise static key).
- The public device code is six characters of base36 derived from BLAKE3 of the Ed25519 public key. The
  engine loads the existing `identity.json` whenever it is present and never regenerates it implicitly, so
  the same data folder always produces the same device code across restarts. Deleting the data folder (or
  the identity file) is the only way to get a new code. Each instance must use its own data folder.
- Latest Transfers cards are stored separately in `shortcuts.json` (most recent 8): code, name, platform,
  color, font key and last-used time. They are convenience data: a missing or corrupt file is ignored, and
  they never affect identity or security. Normalization validates code/color/font, fills missing colors
  with a random choice from the 12-color palette, and fills a missing/invalid font with `inter`, then
  writes the file back so a card keeps its random color. Cards are only created/updated when a transfer
  reaches `completed`, using the peer name and OS platform learned during the handshake. `update_shortcut`
  edits name (`<= 48` chars, control characters stripped), color (`#rrggbb` only) and font (fixed key list);
  `remove_shortcut` deletes one entry. Both rewrite the file.
- The X25519 static public key is signed by the Ed25519 identity. The signature is presented inside the
  Noise handshake, so a peer can verify that the Noise static key belongs to the identity whose fingerprint
  matches the code the user typed. No trust in the relay's routing table is required for peer authentication.
- The relay registration challenge is signed with the Ed25519 key and covers both public keys. A client
  cannot register a code it does not own.

## Transfer lifecycle

1. **Registration.** Both engines connect to `ws(s)://relay/ws`. The server sends a random 32-byte nonce; the
   client responds with `hello` containing its code, identity key, Noise static key and signature. The
   server checks the proof and code derivation, rejects duplicate online codes, and replies `welcome` with
   relay host/port. The client marks itself online.
2. **Request.** The sender validates the recipient code and selected files, applies a five-second outgoing
   cooldown, builds a `RequestBody` with local metadata (`name`, `size`), signs it, stores an outgoing
   transfer in `waiting`, and forwards the envelope through the relay. The server verifies the envelope
   signature, sender/recipient match and freshness, applies its own five-second per-code request cooldown
   before routing it, and returns an immediate `offline` error if the target is not connected. The
   recipient applies a third five-second per-peer cooldown and caps unaccepted requests at 12.
3. **Consent.** The recipient engine verifies the envelope signature, code binding, freshness and duplicate
   id, then creates an incoming transfer in `incoming` and publishes a snapshot. No listening socket, relay
   stream, directory or file is created for it yet. The UI shows every file name and size, and on Windows the
   native popup monitor announces the request on the desktop. The recipient either declines (a `decline`
   signal is sent and both sides show a terminal declined row) or accepts. In the desktop app accepting
   always opens the native folder chooser; the chosen folder is passed as `save_dir`.
4. **Connection offer.** On accept with a folder chosen, the recipient binds a TCP listener on an ephemeral
   port, gathers candidate IPv4 addresses (LAN interfaces, optional `FRAGD_ANNOUNCE_ADDR`, and loopback for
   same-machine use), generates a random 256-bit relay token, and sends `accept` to the sender with those
   candidates and token. (Non-GUI callers such as the CLI may omit `save_dir`; the engine then falls back to
   the announced per-transfer folder under `Downloads/FRAGD`.)
5. **Path selection.** The recipient races its listener against a relay connection attempt. The sender
   tries each candidate with a short TCP connect timeout and a Noise handshake, then falls back to the relay
   if no candidate yields an authenticated channel. Direct attempts and direct failures are silent; the
   first authenticated channel wins. The local listener and relay task are aborted as soon as one path
   succeeds. The selected path (`direct` or `relay`) is included in UI snapshots.
6. **Handshake.** Both ends run Noise XX with their static X25519 key. The responder's bundle travels in
   message 2, the initiator's in message 3. Each side verifies the peer bundle against the remote static
   key, checks the static-key signature against the Ed25519 identity, derives the code from that identity and
   compares it with the expected code (recipient code for sender, verified request sender code for
   recipient). A mismatch aborts.
7. **Data.** The sender sends a header frame with `request_id`, file metadata and total size. The recipient
   checks it exactly matches the request the local user approved. Each file is streamed in 56 KiB chunks,
   followed by a BLAKE3 digest and an explicit file acknowledgement after the recipient flushes, verifies and
   renames the temporary file. After the last file the sender sends a transfer end marker and waits for the
   final acknowledgement before marking the row complete.
8. **Cleanup.** Destination directories are created lazily only after handshake and header validation. Temp
   files and already-finalized files from a failed/cancelled receive are removed by a drop guard, including
   when the task future is cancelled. Sockets close on drop.

## State machine

```
outgoing:  waiting ──accept──► connecting ──handshake──► transferring ──acks──► completed
              │                    │                          │
              ├─decline──────────► declined                  ├─cancel/failure──► cancelled / failed
              ├─offline/error────► failed                    │
              └─cancel───────────► cancelled                 │
incoming:  incoming ──accept──► connecting ──handshake──► transferring ──acks──► completed
              │                    │                          │
              ├─decline──────────► declined                  ├─cancel/failure──► cancelled / failed
              ├─cancel───────────► cancelled                 │
              └─relay lost───────► failed                    │
```

Terminal rows are kept for history (up to 40) and can be dismissed. Active rows cannot be dismissed.

## Failure handling

| Situation | Behaviour |
| --- | --- |
| Relay unreachable at startup or later | Connection state goes `offline` with a short reason; the WebSocket task retries with backoff 0.5 s → 8 s. Pending outgoing `waiting` and incoming `incoming` rows fail because their signaling channel is gone; active direct/relay transfers may continue. |
| Recipient code offline | Server responds with an `offline` error carrying the request id; sender row fails immediately with "Device … is offline." |
| Second request inside 5 seconds | Sender engine rejects it locally with "Please wait Ns before sending another request." and creates no transfer. If a modified client bypasses that, the relay returns `rate_limited` keyed by the authenticated device code; if that is bypassed too, the recipient drops the request and answers `cancel`. |
| Too many unaccepted requests | Outgoing attempts are still rate-limited; the recipient holds at most 12 pending incoming requests and rejects extras with `cancel`. |
| LAN handshake flood | The temporary direct listener allows at most 32 concurrent Noise handshakes; extra connections are closed immediately. |
| Relay/registration flood | The relay caps pending unpaired TCP streams at 4,096, registered clients at `max_clients` (10,000), and cleans up stale entries. |
| Attempt to change a device code | The relay recomputes the code from the identity key in `hello`; a different code or signature is rejected (`registration_failed`). A second connection for an online code is rejected (`already_connected` for the same identity, `code_collision` for another identity). |
| Duplicate instance or code collision | Server rejects registration with a clear message. The client keeps retrying with backoff and shows the message. Collisions of the 31-bit fingerprint are rare but possible; rotating identity automatically is future work. |
| Direct candidate unreachable | Connect fails in under a second per candidate and the sender moves on. A candidate that accepts TCP but stalls the handshake times out after 6 s. The relay remains available. |
| Relay connection attempt fails | Recipient stops waiting shortly after (4-second grace for a direct handshake in flight) or at the 30-second hard deadline and reports the failure. |
| File changes between request and send | Sender checks actual size before and during reading; if changed it sends an error frame and both sides fail. |
| Checksum mismatch or disk error | Receiver sends an error frame, removes all files it created for this transfer, and both sides show the failure. |
| Peer stalls mid-transfer | Each encrypted frame send/receive has a 30-second inactivity timeout; the stalled transfer fails, the socket closes and the receiver's drop guard cleans partial files. |
| User cancels active transfer | Local cancel signal aborts the task future (drop guard cleans up), a cancel signal is forwarded so the peer also aborts and marks cancelled. |
| Name collision in destination | Incoming names are sanitized and compared case-insensitively; existing names get ` (1)`, ` (2)`, … before the extension. Existing files are never overwritten. |
| Zero-byte files | Accepted; file hash is the empty BLAKE3 digest and a standalone ack still completes. |
| App closed mid-transfer | Window closes, popup monitor stops/joins (closing any open popup), engine shutdown joins its thread; OS closes sockets. The peer sees an interrupted connection and fails; receiver drop guard cleans its partial files. |
| Popup closed without a choice | The request stays pending in the app and is not popped again for that request. The in-app Accept/Decline buttons remain available. |
| Popup open while request is handled in-app | The popup's 400 ms timer notices the request left `incoming` and closes itself. |
| Folder picker cancelled on Accept | No acceptance is sent; the request stays pending. The popup is already closed for that request, so the user continues in the app window. |

## Resource use

- Rust core release DLL is roughly 3 MB on Windows x64; the C++ executable is roughly 160 KB plus the
  system WebView runtime that ships with Windows.
- Streaming buffers are bounded: 56 KiB file chunks, one encrypted frame at a time, plus snapshot JSON.
- The engine uses two Tokio worker threads; transfers are sequential per transfer and can run concurrently
  across independent transfers.
- Progress notifications are throttled to roughly 12 per second; the UI polls hints every 90 ms and only
  fetches a snapshot when a hint arrived.
- The snapshot includes all transfers and file metadata. With the default limits (2,000 files, 40 terminal
  rows) it stays small, though a pathological request with 2,000 very long names will produce a larger JSON
  snapshot. This is acceptable for the target use case; paging can be added if needed.

## Key tradeoffs and potential problems

1. **No NAT hole punching.** Direct connections work on a LAN or when a listener is reachable (public address
   or manual port forwarding advertised via `FRAGD_ANNOUNCE_ADDR`). Across typical consumer NATs, FRAGD uses
   the encrypted relay. Adding ICE/STUN or UPnP would improve direct-path coverage at the cost of significant
   complexity; the relay keeps cross-network transfers working meanwhile.
2. **Short code entropy.** Six base36 characters give about 31 bits. The handshake binds the code to the
   identity key, so a passive or honest relay cannot impersonate a peer. An actively malicious relay could
   grind an Ed25519 key whose code matches a target (birthday/search cost around 2^31 hashes) and attempt a
   man-in-the-middle. This is the inherent cost of a six-character AnyDesk-style code without a trusted
   directory or a PAKE. See `docs/SECURITY.md`.
3. **Signaling metadata.** With plain `ws://`, a network observer can read device codes, request timing, file
   names and sizes on the signaling hop. Deployments should use `wss://`. File contents are always
   end-to-end encrypted. An application-layer sealed envelope for signaling is a possible future improvement.
4. **No resume.** An interrupted transfer must be restarted. Per-file temp handling gives the groundwork for a
   resumable protocol (request id + offset negotiation) without changing identity or transport.
5. **One identity per data folder.** Two copies of the app using the same data folder fight over the same
   code; the server rejects the duplicate connection (`already_connected`). This is intentional to keep
   routing unambiguous.
6. **OS pickers on Linux are external tools.** `zenity` and `kdialog` are optional system utilities. If
   neither is installed the app reports a clear error. A native portal/GTK file chooser would remove this
   dependency in a future Linux-specific build.
7. **The desktop popup is Windows-only in this milestone.** Linux and macOS builds keep the in-app request
   row and chooser-on-Accept flow; native popups there would use the same `fragd_bridge_pending_requests`
   C helper with a portal notification or `osascript` dialog.
8. **Android is implemented; iOS is not.** Android reuses the Rust engine through JNI and the same web UI;
   it saves received files into its app-specific Downloads folder and keeps running while the activity is
   alive. iOS still needs a Swift/WebKit host, a document picker bridge, background/relay lifecycle and
   packaging. Neither mobile platform has the native Windows popup; incoming requests appear in-app.
9. **LAN broadcast discovery can be blocked.** Guest Wi-Fi/client isolation, VPNs with strict broadcast
   filters or unusual network setups may prevent UDP discovery. Manual `--server` mode remains available,
   and the embedded relay is still reachable by IP if direct LAN TCP works.
