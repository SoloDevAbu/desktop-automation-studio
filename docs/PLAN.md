# Desktop Automation Studio — master plan

## Context

The repo (`SoloDevAbu/desktop-automation-studio`, public, default branch `main`) holds only a `README.md`. We are building a visual, offline-first desktop automation app (local n8n / Shortcuts / Power Automate) for Windows, macOS and Linux. The two hard requirements beyond features are:

1. **Lowest possible RAM, CPU and disk use**, especially while idle in the tray.
2. **An efficient CI/CD pipeline** that verifies builds, caches aggressively, and does not redo on merge what the PR already proved.

Work is split into phases. Each phase is built by its own session in its own worktree and lands as one PR. This session is the master: it starts phase sessions, reviews their PRs, squash-merges when CI is green, and starts the next phase.

Decisions already made with the user:
- Master session merges phase PRs (squash) once CI is green and the diff is reviewed.
- Video/audio nodes use the system's FFmpeg (detected at runtime, clear hint if missing). Nothing is bundled.
- Up to two phase sessions run in parallel when their files do not overlap.

## Tech stack

Pinned to what is installed locally (Phase 0 confirms mutual compatibility against official docs and commits lockfiles).

| Area | Choice |
|---|---|
| Shell | Tauri 2 |
| Frontend | React 19, TypeScript (strict), Vite, pnpm 10.29.3 (`packageManager`), Node 24 (`.nvmrc`) |
| Canvas / state / style | `@xyflow/react` (node editor), `zustand`, Tailwind CSS v4 |
| Backend | Rust stable pinned in `rust-toolchain.toml` (1.100.1), Cargo workspace, `tokio` (2 worker threads) |
| Database | SQLite via `rusqlite` (`bundled`, FTS5), WAL mode |
| Rust→TS types | `ts-rs` generated bindings (one source of truth for workflow/node types) |
| Rust libs | `notify` (file watch), `reqwest` + rustls (HTTP), `zip` / `tar` / `flate2`, `image` (limited formats), `croner` (cron), `serde` |
| Tauri plugins | `global-shortcut`, `autostart`, `single-instance`, `dialog`, `opener` |
| Tests | Vitest + React Testing Library, Playwright, Rust unit + integration tests, `criterion` benches |
| Quality | ESLint, Prettier, `rustfmt`, Clippy (`-D warnings`) |

Explicitly not used: no embedded JS/Python runtime, no bundled FFmpeg, no Electron-style helper processes, no cloud account.

## Architecture

```
crates/
  core/      workflow model, DAG executor, expressions/variables, node trait + registry (no Tauri dependency)
  nodes/     action nodes (files, archive, media, app control, HTTP, scripts)
  triggers/  file watch, schedule, hotkey bridge, app-launch, manual
  store/     rusqlite schema, migrations, workflows, execution history, FTS5 search
src-tauri/   thin shell: commands, events, tray, window lifecycle, autostart
src/         React app (editor, history, templates, settings)
e2e/         Playwright specs
templates/   built-in workflow JSON files
```

Key design rules (these are what make it efficient and let phases run in parallel):

- **Headless core.** `crates/*` never depend on Tauri, so the engine is tested with plain `cargo test` and runs in tray mode without any webview.
- **Schema-driven nodes.** Each node declares its metadata (id, category, inputs, config fields, outputs) in Rust. The UI renders the palette and config forms from that schema, so adding a node needs no frontend change.
- **Tray mode = one small process.** Closing the main window *destroys* the webview (not hides it), so WebView processes exit and only the Rust process stays. Autostart launches with `--background` and creates no window at all.
- **No polling.** File triggers use OS events (`notify`); the scheduler sleeps until the next due time; the app-launch watcher only runs while such a trigger is enabled.
- **Bounded history.** Node outputs are size-capped, history has a retention policy and is pruned in the background.
- **Lazy frontend.** Editor, history and templates are separate lazy chunks; long lists are virtualised.
- **Small binary.** Release profile: `opt-level="s"`, `lto="fat"`, `codegen-units=1`, `panic="abort"`, `strip=true`; minimal crate features.

Efficiency budgets (measured in Phase 6, then enforced in CI):

| Metric | Target |
|---|---|
| Idle RAM in tray (no window) | ≤ 30 MB |
| Idle CPU | ~0 % |
| Windows installer size | ≤ 10 MB |
| Cold start to usable window | < 1 s |
| Initial JS (gzip) | ≤ 200 KB |

## CI/CD design

Workflows in `.github/workflows/`:

**`ci.yml` — on `pull_request`**
- `concurrency` per PR with `cancel-in-progress`.
- `changes` job (path filter): frontend-only PRs skip Rust jobs, Rust-only PRs skip frontend jobs, docs-only PRs skip both.
- `frontend` (Ubuntu): pnpm store cache → ESLint, Prettier check, `tsc`, Vitest, `vite build`, Playwright (browser cached by version).
- `rust-lint` (Ubuntu): `cargo fmt --check`, Clippy.
- `rust-test` (matrix Ubuntu / Windows / macOS): `cargo test --workspace` plus a debug compile of `src-tauri` — this is the cross-platform build verification. No installer bundling on PRs.
- `ci-ok`: single required status that aggregates the above (so skipped jobs do not block merging).
- Rust cache: `Swatinem/rust-cache`, **saved only from `main`**, restored on PRs. PRs compile only the workspace crates.

**`main.yml` — on `push` to `main`**
- Does **not** re-run lint or tests. It first compares the pushed commit's tree with the merged PR's head tree; with squash-merge on an up-to-date branch these are identical and the PR checks already cover it.
- Its only job is cache seeding: a cache lookup on the exact key (toolchain + `Cargo.lock` / `pnpm-lock.yaml`); on a hit it exits in seconds, on a miss it builds dependencies once and saves the cache for future PRs.
- If the trees differ (branch was not up to date, or a direct push) it falls back to calling the full CI as a reusable workflow.

**`release.yml` — on `v*` tag or manual dispatch**
- `tauri-apps/tauri-action` matrix (Windows NSIS, macOS dmg, Linux AppImage + deb) → draft GitHub Release. Unsigned for now; signing and auto-update are a later decision.
- Reports installer sizes against the budget.

Repo settings applied in Phase 0 (via `gh`): squash-merge only, require `ci-ok`, require branch up to date before merge, auto-delete merged branches.

## Testing approach

1. **Local first**: `pnpm lint`, `pnpm test`, `cargo test --workspace`, then Playwright against the Vite dev server with mocked Tauri IPC, then `pnpm tauri dev` on this Windows machine to exercise the real app (tray, triggers, file operations).
2. **If something blocks locally** (missing tool, OS-specific behaviour, macOS/Linux checks): push the branch and use the GitHub Actions run as the test environment.
3. Each phase PR must be green on all three OSes before the master session merges.

## Phases (one session, one worktree, one PR each)

| # | Phase | Main paths | Depends on |
|---|---|---|---|
| 0 | **Foundation**: scaffold Tauri 2 + React + Vite, workspace crates (empty), lint/format/test tooling, pinned toolchains, release profile, all three workflows, repo settings | whole repo | — |
| 1 | **Engine + storage**: workflow model, DAG executor, variables/expressions, logic nodes (if/else, filter, loop, delay, set variable), node registry + schema, SQLite schema + migrations, execution recording, Tauri commands for CRUD/run, `ts-rs` bindings | `crates/core`, `crates/store`, `src-tauri` | 0 |
| 2 | **Visual builder**: app shell, workflow list, canvas, node palette, schema-driven config panel, manual run with live node status | `src/`, `e2e/` | 1 |
| 3 | **Action nodes**: file ops (move/copy/rename/organise), compress/extract, image resize/compress/convert, FFmpeg nodes, launch app / open URL / run command, HTTP request, shell / PowerShell / Python scripts (timeouts, process-tree kill) | `crates/nodes` | 1 |
| 4 | **Triggers + background**: file/folder watch, schedule (cron + interval), global hotkey, app-launch, tray menu, destroy-window-on-close, autostart, single instance | `crates/triggers`, `src-tauri` | 3 |
| 5 | **History, templates, import/export**: execution history UI (logs, errors, duration, per-node output, FTS search), template library, workflow export/import as JSON files | `src/`, `templates/`, small `crates/store` additions | 2 |
| 6 | **Performance + release**: criterion benches, startup/RAM/size measurement scripts, CI budget checks, native smoke test, first tagged release build | `benches/`, `scripts/`, workflows | 4, 5 |

Run order: **0 → 1 → (2 ‖ 3) → (4 ‖ 5) → 6**. Parallel pairs touch disjoint folders; the node schema contract from Phase 1 is what keeps them independent.

## Master-session protocol

For each phase:
1. Start a session (own worktree, branched from current `main`) with a brief containing: phase scope and paths from the table, the architecture rules above, the efficiency budgets, the testing approach, "open one PR against `main` when local checks pass", and "do not touch paths owned by a parallel phase".
2. When it reports back, verify the PR diff and CI result here (a report is not proof).
3. Send fixes back to the same session if needed.
4. Squash-merge when `ci-ok` is green; confirm `main.yml` took the short path.
5. Start the next phase(s) per the run order and keep the user posted at each merge.

This plan file is also committed as `docs/PLAN.md` in Phase 0 so every phase session reads the same source.

## Verification

- **Per phase**: local lint + unit + Playwright + `pnpm tauri dev` manual check on Windows; PR green on Ubuntu/Windows/macOS.
- **CI efficiency**: after Phase 0 merges, open a trivial follow-up PR and confirm (a) Rust cache restores from `main`, (b) a docs-only change skips build jobs, (c) the post-merge `main.yml` run finishes in seconds without re-running tests.
- **End to end (after Phase 5)**: build a workflow "watch folder → if image → resize → move → HTTP webhook", close the window, drop a file in the folder, confirm it runs from the tray and appears in history with per-node output.
- **Budgets (Phase 6)**: measured RAM/CPU/installer size/start time recorded in the PR and enforced by CI.
