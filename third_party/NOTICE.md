# Third-party notices

FRAGD vendors two small header-only dependencies so the desktop host can be built offline:

- **webview** (`third_party/webview/`) — MIT License, Copyright (c) 2017 Serge Zaitsev,
  Copyright (c) 2022 Steffen André Langnes. See `third_party/webview/LICENSE`.
  Project: https://github.com/webview/webview (tag `0.12.0`).
- **Microsoft Edge WebView2 SDK headers** (`third_party/webview2/`) — see
  `third_party/webview2/LICENSE.txt` and `third_party/webview2/NOTICE.txt`.
  The SDK headers are used at compile time with the WebView2 Runtime already present on
  Windows 10/11. No Microsoft binary is bundled by this repository.

- **Inter Variable font** (`web/fonts/inter-latin-wght-normal.woff2`,
  `web/fonts/inter-latin-ext-wght-normal.woff2`) — SIL Open Font License 1.1, Copyright (c) 2016 The Inter
  Project Authors. See `web/fonts/INTER-LICENSE.txt`. Files taken from the `@fontsource-variable/inter`
  package already present in the local Lagu workspace.

Rust crate dependencies are resolved through Cargo and keep their own licenses; run
`cargo metadata` or `cargo about` to produce a full dependency license report.
