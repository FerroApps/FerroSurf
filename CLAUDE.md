# CLAUDE.md

## Overview
FerroSurf is a web browser in Rust (edition 2024) built on the Servo engine, taken from git: our fork
FerroApps/FerroServo, branch `ferrosurf` (upstream servo/servo `main` + our patches, e.g. Media Source
Extensions behind `dom_media_source_enabled`), pinned with `rev = "<sha>"` in `crates/ferrosurf/Cargo.toml`
(two entries, the Linux one adds `media-gstreamer`; not crates.io). Engine fixes go to FerroServo
(feature branch -> PR into `ferrosurf`), never upstream. `servo-bump.yml` weekly rebases the fork
(`ferroservo-rebase.sh`, secret `FERROSERVO_DEPLOY_KEY`) and bumps the rev (`servo-bump.sh [sha]`),
opening a PR from `chore/servo-bump` (see docs/servo.md). The chrome is winit + egui 0.36 (egui_glow); Servo
renders each tab into an `OffscreenRenderingContext` that egui composites through a GL paint callback. Native MCP:
the browser is an MCP server (tools to drive tabs/pages) and an MCP client for the built-in
AI assistant.

## Commands
- `cargo run -p ferrosurf -- [URL]` — run (first build compiles Servo + SpiderMonkey: ~1 h).
- `cargo run -p ferrosurf -- --screenshot out.png --window-size 1280x800 <url>` — render to PNG
  (headless: `xvfb-run -a -s "-screen 0 1400x900x24" ...`; needs `libxkbcommon-x11-0`, `libegl1`).
- `--data-dir <dir>` (or `FERROSURF_HOME`) for a throw-away profile root; `--load-extension <dir>`;
  `--mcp-stdio` bridges stdio to the running browser's MCP endpoint.
- `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test --workspace`.
  Library crates alone (no Servo build): `-p ferrosurf-core -p ferrosurf-extensions -p ferrosurf-mcp -p ferrosurf-update`.
- Servo bump: `.github/scripts/servo-bump.sh [sha]` (rev in `crates/ferrosurf/Cargo.toml` + `cargo update -p servo`);
  every servo crate comes from that one rev. Servo's embedding API moves: expect small fixes per bump.

## Architecture
- `crates/ferrosurf-core` — profiles, settings, bookmarks, history (SQLite), session, downloads,
  permissions, search engines, omnibox, importers. No engine dependency.
- `crates/ferrosurf-extensions` — WebExtension subset (content scripts as Servo user scripts,
  DNR rules) and the ad/tracker blocker.
- `crates/ferrosurf-plugins` + `ferrosurf-plugin-sdk` — native WASM plugins (wasmi, permissions,
  zero cost when disabled); examples in `examples/plugins` (own workspace, `build.sh`).
- `crates/ferrosurf-passwords` — Bitwarden CLI client, WebAuthn polyfill + passkey authenticator.
- `crates/ferrosurf-mcp` — JSON-RPC, MCP HTTP server + stdio bridge, MCP client, browser tools,
  assistant loop (Anthropic / OpenAI-compatible).
- `crates/ferrosurf-update` — in-app updater (no Servo/egui): GitHub `releases/latest` check
  (ETag, `FERRO_RELEASE_API`), install-method detection, verified download (ureq, SHA-256),
  safe tar.gz/zip extraction, atomic install with rollback into the `install.sh` layout or the
  Windows zip folder. App glue: `updater.rs` (worker threads, schedule, `updater.json` in the
  data root), `ui/updates.rs` (banner), Ajustes → Actualizaciones; restart = quit + respawn.
- `crates/ferrosurf` — the app: `app.rs` (Servo, windows, engine events, MCP commands),
  `window.rs` (tabs, input, GL composition), `delegate.rs` (Servo callbacks → queued events),
  `internal_pages.rs` (`ferro://`, `ferro-extension://`), `ui/` (egui chrome).
- Page ↔ browser calls go through `bridge.rs` (`prompt()` with a magic prefix): treat every call
  as untrusted (origin comes from the tab URL; sensitive actions need user consent).
- Servo is single-threaded (`Rc`); MCP/assistant/downloads run on tokio and talk to the UI
  thread through channels + `EventLoopProxy` wakes.

## Conventions
- English for code, comments and commits (Conventional Commits: `feat:`, `fix:`, `chore:`,
  `docs:`, `test:`). Spanish is the SOURCE language of user-facing copy; English comes from
  the catalog. Adding a string: write `tr("Texto en español")` (or `trf(tr("{n} archivos"),
  &[("n", &n)])` for values; whole sentences, plurals as separate strings), then add
  `("Texto en español", "English text")` to `crates/ferrosurf-core/src/i18n/en.rs`.
  `cargo test -p ferrosurf-core i18n` fails for a `tr("…")` literal (or an internal page
  `{{T:…}}`/`{{H:…}}`/`{{J:…}}` marker) that has no entry. Not translated: logs, MCP tool
  names/descriptions, system prompts, ids, brand names, web content.
- Settings structs use `#[serde(default)]` so old/new settings files always load.
- UI code never blocks; mutate settings then `mark_settings_dirty()` and push
  `Cmd::App(AppCmd::SettingsChanged)`.

## Workflow quirks
- Work on feature branches off `development`; PRs target `development`.
- `version.yml` (helper `.github/scripts/version.sh`) bumps the `[workspace.package]` version
  (do not bump by hand) and merges `main` back into `development` after each main bump.

## Deployment
Releases are automatic: `.github/workflows/release.yml` chains off "Version" via `workflow_run`,
builds on ubuntu-22.04 and windows-latest, and creates GitHub Release `v<version>` with
`ferrosurf-v<ver>-linux-x86_64.tar.gz` and `ferrosurf-v<ver>-windows-x86_64.zip` (+ `.sha256`).
Linux users run `install.sh` (`curl ... | sh`; `-s -- --uninstall`); test it with
`FERRO_RELEASE_API=file://...`.

## Gotchas
- Omnibox: while unfocused it shows `omnibox::display_url` (no `https://`), while focused the full
  URL. The click that focuses it is laid out on the *displayed* text, so egui's caret/char indices
  from that frame must go through `display_to_edit_index`; never compute a selection length from
  the frame's buffer (v0.3.0 selected only 28 of 36 chars). A plain focusing click selects all on
  release (`focus_click_selection`), a drag keeps its range, a click while focused places the caret.
- Servo ships several web APIs behind prefs that default OFF (`servo-config` `Preferences`:
  IntersectionObserver, IndexedDB, Web Animations, container queries, …;
  `:has()` is not wired up at all). Scripts that call a missing constructor throw and leave blank pages (DuckDuckGo Images' grid). `settings.experimental_web_features`
  (default on, applied in `app.rs` when Servo is built) turns on IntersectionObserver; check the
  prefs before blaming the blocker. `blocker::tests::builtin_list_allows_duckduckgo_images` guards
  the blocker side; never fake another browser's UA to work around engine gaps.
- Dark web pages: Servo resolves system colours (`CanvasText`, `Field`, ...) for `color-scheme: normal`
  from the `prefers-color-scheme` theme, while its canvas stays white, so with "dark mode on web pages" every
  page that never opted into dark mode drew light text on white. `web_style.rs` installs a user-origin
  `:root { color-scheme: light }`, which any author `color-scheme` overrides, plus a user script that copies a
  dark-capable `<meta name="color-scheme">` into an author rule (Servo ignores that meta in CSS). Known gap:
  a page that opts into dark but paints no background still gets the white canvas.
- Quit (`App::quit` + `App::exiting`, `src/shutdown.rs`): our state (session, settings, history, MCP
  marker) is saved and the windows destroyed first (window gone in < 100 ms); then Servo is dropped,
  which flushes cookies/HSTS but waits for every script thread WITHOUT a timeout (a page in a sync
  XHR to a dead server hung the process forever). A `Watchdog` bounds that to
  `ENGINE_SHUTDOWN_DEADLINE` and then `_exit`s / `TerminateProcess`es (never `process::exit`:
  SpiderMonkey's static destructors crash with Servo threads alive), starting a pending update
  restart first. Never add unbounded work after the windows close. Test:
  `xvfb-run -a cargo test -p ferrosurf --test quit_deadline` (skips without a display).
- Servo has no response timeout, and while a top-level navigation waits for a response it drops
  every other `load()`/`reload()` of that webview (a webview with no document yet logs "LoadUrl for
  unknown browsing context"): the tab stayed blank forever. Load and reload tabs only through
  `BrowserWindow::load_in_tab` / `reload_tab`, which replace the webview when the tab has no
  document or its load got no document for `tab::LOAD_STALL` (`Tab::load_needs_new_webview`).
  Servo reports only load status *changes* (a new or reloaded webview is already `Started`).
