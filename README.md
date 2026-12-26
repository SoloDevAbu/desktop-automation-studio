# Desktop Automation Studio

A visual, offline-first automation app for Windows, macOS and Linux: a local n8n / Apple Shortcuts / Power Automate. Draw a workflow on a canvas, let a folder, a schedule, a hotkey or a starting program trigger it, and leave it running in the tray. Everything stays on your computer: no account, no cloud, no embedded scripting runtime.

It is built to stay out of the way. In the tray it is one process of 16–29 MB that uses no CPU until something happens, and the Windows installer is 3.3 MB.

![The workflow editor: steps on the left, the canvas, and the settings of the selected step](docs/images/editor.png)

![History: every run with the output of each step](docs/images/history.png)

## Features

- **Visual editor.** Drag steps onto a canvas and connect them. Each step's settings form is generated from the step's own description, with a picker for values of earlier steps, undo/redo and validation before a run.
- **Triggers.** Folder watch (OS file events, with name patterns and a wait for files that are still being written), schedule (interval or cron), global hotkey, program started or closed, and manual. Triggers have guard rails: overlap rules, a rate limit, and a stop for workflows that trigger themselves. See [docs/TRIGGERS.md](docs/TRIGGERS.md).
- **26 action steps.**
  - Files: move, copy, rename, delete (to the recycle bin), create folder, list, info, read and write text, organize a folder by type or date.
  - Archives: zip and tar.gz, compress and extract.
  - Images: resize, compress, convert (JPEG, PNG, WebP, GIF, BMP).
  - Video and audio: convert, compress, extract audio, using the FFmpeg installed on the system.
  - Apps: launch a program, open a URL or file, run a command.
  - Network: HTTP request.
  - Scripts: shell, PowerShell, Python (using the interpreters on the system), with timeouts and process-tree kill.
  - Logic: if / else, filter, loop, delay, set variable, log.
- **Expressions.** Any setting can use `{{ }}` placeholders: `{{ input.path }}`, `{{ upper(trigger.extension) }}`, `{{ vars.count + 1 }}`. It is a small safe language, not a script engine. See [docs/NODES.md](docs/NODES.md).
- **Runs in the tray.** Closing the window removes the whole web view and leaves one small process with the triggers armed. Launch at login starts it without a window. The tray menu opens the window, pauses all automations or runs a workflow now.
- **History.** Every run with its duration, the output of each step, the log and errors; filter by workflow, status and date, and search the text. History is bounded by a retention setting.
- **Templates.** 17 ready-made workflows, six of them built around a trigger (sort new downloads, resize dropped images, nightly zip backup, uptime check, hotkey script, app-start log).
- **Import and export.** A workflow is one JSON file.

## Install

There is no published release yet. Installers are built by the [Release workflow](.github/workflows/release.yml): Windows (NSIS `.exe`) and macOS (universal `.dmg`). They are **unsigned**, so the operating system warns on first start:

- **Windows**: SmartScreen shows "Windows protected your PC". Choose *More info* → *Run anyway*. The app needs the WebView2 runtime, which Windows 10 and 11 already include; the installer downloads it if it is missing.
- **macOS**: right-click the app → *Open* the first time, or allow it under *System Settings → Privacy & Security*.
- **Linux**: no installer is released for now. The app builds and is tested on Linux, so you can build it from source (`pnpm tauri build --bundles deb`, see below). The tray icon needs an AppIndicator-compatible desktop.

Optional: install [FFmpeg](https://ffmpeg.org/) for the video and audio steps, and Python for the Python script step. The app tells you when a step needs one that is missing.

## Build from source

Prerequisites: Node 24 (`.nvmrc`), pnpm 10.29.3 (`packageManager`), Rust 1.100.1 (`rust-toolchain.toml`, installed automatically by rustup), and the [Tauri system prerequisites](https://tauri.app/start/prerequisites/) for your OS.

```sh
pnpm install
pnpm tauri dev        # the desktop app with hot reload
pnpm dev              # frontend only, in a browser at http://localhost:1420 (mock backend)
pnpm tauri build      # release build; installers land in target/release/bundle/
```

### Checks

```sh
pnpm lint             # ESLint
pnpm format:check     # Prettier (pnpm format to fix)
pnpm typecheck        # tsc
pnpm test             # Vitest
pnpm build            # typecheck + production frontend build
node scripts/bundle-size.mjs   # JS bundle budget (after a build)
pnpm test:e2e         # Playwright (first run: pnpm exec playwright install chromium)

cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Benchmarks are a separate package so that they never slow these down: `cd benches && cargo bench`.

## Footprint

Budgets were set before the first line of code and are measured, not estimated. Numbers below are from the release build on Windows 11 (Core i5-10310U, 8 GB RAM); how each is measured, the scripts to repeat it and the benchmark results are in [docs/PERFORMANCE.md](docs/PERFORMANCE.md).

| Metric | Budget | Measured |
|---|---|---|
| Idle RAM in the tray, started at login (no window) | ≤ 30 MB | 15.2 MB, one process |
| Idle RAM in the tray, after closing the window | ≤ 30 MB | 29.3 MB, one process |
| Idle CPU in the tray, folder watch + schedule armed | ~0 % | 0 ms of CPU time in 120 s |
| Windows installer | ≤ 10 MB | 3.30 MB |
| Cold start to usable window | < 1 s | window in 0.05 s, content in 0.93 s (median of 6, machine short of memory); 0.83 s on a quiet machine |
| Initial JavaScript (gzip) | ≤ 200 KB | 75.2 KB |

Installers from the release workflow: Windows 3.3 MB, macOS universal dmg 8.22 MB. Linux installers are not built for now (when last built: deb 4.86 MB, AppImage 79.7 MB).

How it stays small: the engine is plain Rust with no web view dependency, triggers wait on OS events (a folder watch adds one cheap check every 30 s), closing the window destroys the web view instead of hiding it, history is size-capped, pages are lazy chunks, crate feature lists are minimal, and the release profile optimises for size with fat LTO.

## Stack and layout

| Area | Choice |
|---|---|
| Shell | Tauri 2 |
| Frontend | React 19, TypeScript 6 (strict), Vite 8, Tailwind CSS v4, `@xyflow/react`, `zustand` |
| Backend | Rust 1.100.1, Cargo workspace, `tokio` (2 worker threads), SQLite via `rusqlite` (bundled, FTS5, WAL) |
| Tests | Vitest + React Testing Library, Playwright, Rust unit and integration tests, criterion benchmarks |
| Quality | ESLint, Prettier, rustfmt, Clippy (`-D warnings`) |

```
crates/
  core/      das-core      workflow model, executor, expressions, node registry (never depends on Tauri)
  nodes/     das-nodes     action steps
  triggers/  das-triggers  folder watch, schedule, hotkey, app-launch triggers and their guard rails
  store/     das-store     SQLite schema, history, search
src-tauri/   thin Tauri shell: commands, tray, window life cycle, plugins
src/         React app (editor, history, templates, settings)
e2e/         Playwright specs (run against Vite with a mock backend)
templates/   built-in workflow templates, compiled into the binary
benches/     criterion benchmarks and the das-seed tool (not a workspace member)
scripts/     size, start-up and idle measurement scripts
docs/        PLAN, IPC, NODES, TRIGGERS, PERFORMANCE
```

## CI

Workflows live in `.github/workflows/`. The design goal: a pull request proves the change once, and nothing is proven twice.

- **`ci.yml`** runs on every pull request.
  - `changes` filters by path: frontend-only changes skip the Rust jobs, Rust-only changes skip the frontend job, docs-only changes skip both.
  - `frontend` (Ubuntu): ESLint, Prettier, `tsc`, Vitest, production build, the **bundle-size budget**, Playwright.
  - `rust-lint` (Ubuntu): rustfmt and Clippy.
  - `rust-test` (Ubuntu, Windows, macOS): `cargo test --workspace` and a debug compile of the shell. This is the cross-platform build check; no installers are built on pull requests.
  - `ci-ok` is the only required check. It is an allowlist: every job must end `success`, or `skipped` when the path filter excluded it. A job that failed, was cancelled, or never got a runner (GitHub reports that as `abandoned`) blocks the merge.
  - Caches (pnpm store, Playwright browser, Rust dependencies) are only **restored** here.
- **`main.yml`** runs on pushes to `main`. It compares the pushed tree with the head of the merged pull request; with squash-merge on an up-to-date branch they are identical and that pull request's `ci-ok` already covers it, so lint and tests are **not** run again. Its job is to seed the caches pull requests restore: an exact-key lookup that ends in seconds on a hit and builds dependencies once on a miss. Only a direct push or a differing tree runs the full CI.
- **`release.yml`** runs on `v*` tags or by hand. It builds the Windows and macOS installers, writes their sizes to the job summary and **fails when the Windows installer exceeds 10 MB**. A tag creates a draft GitHub Release with the installers; a manual run only keeps them as workflow artifacts and publishes nothing, which makes it the on-demand size check for any branch.

`main` is protected: squash-merge only, `ci-ok` required, branch must be up to date.

## Documentation

- [docs/PLAN.md](docs/PLAN.md): architecture, budgets, CI design, how the project was built in phases
- [docs/NODES.md](docs/NODES.md): the step contract and expressions; how to add a step
- [docs/TRIGGERS.md](docs/TRIGGERS.md): trigger settings, payloads, guard rails, tray life cycle
- [docs/IPC.md](docs/IPC.md): commands and events between the app and its backend
- [docs/PERFORMANCE.md](docs/PERFORMANCE.md): measurements, benchmarks and the scripts behind them
- [templates/README.md](templates/README.md): adding a template
