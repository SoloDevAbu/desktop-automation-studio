# Desktop Automation Studio

A visual, offline-first desktop automation app for Windows, macOS and Linux — a local n8n / Apple Shortcuts / Power Automate. Build workflows on a canvas, trigger them from file changes, schedules or hotkeys, and let them run from the tray. No cloud account, no embedded runtimes.

Two things matter as much as features:

- **Small footprint.** Budgets: idle tray RAM ≤ 30 MB, ~0 % idle CPU, Windows installer ≤ 10 MB, initial JS ≤ 200 KB gzip.
- **Efficient CI.** Aggressive caching, and nothing is re-verified on merge that the pull request already proved.

The project is built in phases; see [docs/PLAN.md](docs/PLAN.md) for the full plan. This repository is currently at **Phase 0 (foundation)**: the app is a placeholder shell.

## Stack

| Area | Choice |
|---|---|
| Shell | Tauri 2 |
| Frontend | React 19, TypeScript 6 (strict), Vite 8, Tailwind CSS v4, `@xyflow/react`, `zustand` |
| Backend | Rust 1.100.1, Cargo workspace, `tokio`, SQLite via `rusqlite` (bundled, FTS5, WAL) |
| Tests | Vitest + React Testing Library, Playwright, Rust unit tests |
| Quality | ESLint, Prettier, rustfmt, Clippy (`-D warnings`) |

## Layout

```
crates/
  core/      das-core      workflow model, executor, node registry (never depends on Tauri)
  nodes/     das-nodes     action nodes
  triggers/  das-triggers  file watch, schedule, hotkey, app-launch triggers
  store/     das-store     SQLite schema, history, search
src-tauri/   thin Tauri shell (window, tray, commands)
src/         React app
e2e/         Playwright specs (run against Vite, no Tauri runtime needed)
templates/   built-in workflow templates
```

## Development

Prerequisites: Node 24 (`.nvmrc`), pnpm 10.29.3 (`packageManager`), Rust 1.100.1 (`rust-toolchain.toml`, installed automatically by rustup), and the [Tauri system prerequisites](https://tauri.app/start/prerequisites/) for your OS.

```sh
pnpm install
pnpm tauri dev        # run the desktop app with hot reload
pnpm dev              # frontend only, in a browser at http://localhost:1420
```

### Checks

```sh
pnpm lint             # ESLint
pnpm format:check     # Prettier (pnpm format to fix)
pnpm typecheck        # tsc
pnpm test             # Vitest
pnpm build            # typecheck + production frontend build
pnpm test:e2e         # Playwright (first run: pnpm exec playwright install chromium)

cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

### Release build

```sh
pnpm tauri build      # installers land in target/release/bundle/
```

## CI

Workflows live in `.github/workflows/`.

- **`ci.yml`** runs on every pull request. A `changes` job filters by path, so frontend-only PRs skip the Rust jobs, Rust-only PRs skip the frontend job, and docs-only PRs skip both. `frontend` lints, type-checks, tests, builds and runs Playwright; `rust-lint` runs rustfmt and Clippy; `rust-test` runs `cargo test --workspace` and a debug compile of the shell on Ubuntu, Windows and macOS. `ci-ok` aggregates them and is the only required check.
- **`main.yml`** runs on pushes to `main`. It does not repeat lint or tests when the pushed tree is identical to the head of the merged PR and that PR's `ci-ok` passed (the normal squash-merge case). Its regular job is cache seeding: an exact-key lookup that exits in seconds on a hit and builds dependencies once on a miss. PRs only restore caches; `main` is the only writer.
- **`release.yml`** runs on `v*` tags or manually. It builds unsigned installers (Windows NSIS, macOS dmg, Linux AppImage + deb) into a draft GitHub Release and reports their sizes.

`main` is protected: squash-merge only, `ci-ok` required, branch must be up to date.
