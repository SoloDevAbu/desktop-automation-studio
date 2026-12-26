# Performance: budgets, measurements and how to repeat them

The application has five budgets (from [PLAN.md](PLAN.md)). This page records what was measured,
how each number is produced, and where CI enforces it.

## Budgets and results

Measured on 2026-12-26 with the release build of this branch (version 0.1.0, all 26 action nodes
and the four trigger types included).

| Metric | Budget | Measured | Result | Enforced by |
|---|---|---|---|---|
| Idle RAM in the tray, started with `--background` | ≤ 30 MB | **15.2 MB** working set (3.1 MB private), 1 process | ok | `scripts/measure-idle.ps1` (local) |
| Idle RAM in the tray, after closing the window | ≤ 30 MB | **29.3 MB** working set (5.1 MB private), 1 process | ok, 0.7 MB to spare | `scripts/measure-idle.ps1` (local) |
| Idle CPU in the tray, one folder watch + one schedule armed | ~0 % | **0 ms** of CPU time in 120 s, both modes | ok | `scripts/measure-idle.ps1` (local) |
| Windows installer (NSIS) | ≤ 10 MB | **3.30 MB** | ok | `release.yml` fails above the budget |
| Cold start to usable window | < 1 s | window after **48 ms**; content on screen after **934 ms** median (6 runs, 848–1315 ms, with 340–590 MB of memory free); 832 ms on a quiet machine with an earlier build; up to 1.6 s at the worst | ok on the median, single runs over | `scripts/measure-startup.ps1` (local) |
| Initial JS (gzip) | ≤ 200 KB | **75.2 KB** | ok | `ci.yml` `frontend` job fails above the budget |

"Working set" is the physical memory of the whole process tree, the number Task Manager shows as
memory; "private" is the part that belongs to the process alone.

Machine: HP laptop, Intel Core i5-10310U (4 cores, 1.7 GHz), 8 GB RAM, NVMe SSD, Windows 11 Pro
(build 26300), WebView2 runtime 159.0.4402.78, Rust 1.100.1.

### What the numbers say

- **Tray mode really is one small process.** Closing the window destroys the webview: the six
  WebView2 processes (about 230 MB together while the window is open) exit a few seconds later
  and only `desktop-automation-studio.exe` remains. Started with `--background` no webview is
  ever created.
- **The closed-window case is close to the budget.** After a window was open the process keeps
  the WebView2 loader and UI libraries mapped, which is why it sits at 29 MB instead of 16 MB.
  Only 5 MB of that is private memory, and Windows trims the rest when memory is wanted: the same
  process measured 16.1 MB a minute later during the end-to-end check, after it had run a
  workflow. Anything that adds resident memory to the shell (a new plugin, a cache that lives as
  long as the process) should be measured with `scripts/measure-idle.ps1` before it is merged.
- **Start-up is dominated by WebView2, not by the application.** The window exists about 50 ms
  after the process starts. The page starts loading at about 690 ms (that is WebView2 starting
  its processes) and paints 140 ms later. The 75.2 KB initial bundle is not where the time goes.
- **Start-up depends on the state of the machine.** With under 1 GB of the 8 GB free (another
  build and a browser running) the same executable needed 1.0–1.6 s to show content, and an
  older build measured next to it, run by run, was just as slow (medians 1527 ms and 1568 ms
  over 7 interleaved runs each). The extra time is all before the page starts loading, that is,
  in WebView2 starting its processes. The budget holds on an idle machine and not on a
  memory-starved one; nothing in the application moves that number. The final build was only
  ever measured with 340–590 MB free: median 934 ms, slowest run (the first) 1315 ms.
- **Idle CPU is too small to measure.** The folder watch waits on OS file events and the
  schedule sleeps until it is due. While a folder watch is armed its folder is also looked at
  every 30 s (one `stat`), so the process does wake up; over 150 s, five such checks, Windows
  still reported 0 ms of CPU time (its clock counts in steps of about 16 ms). The one trigger
  that polls often is "app started or closed" (every 3 s, see [TRIGGERS.md](TRIGGERS.md)); it
  was not enabled in this measurement.

### Sizes

Local build (`pnpm tauri build --bundles nsis`, Windows x64):

| File | Size |
|---|---|
| `desktop-automation-studio.exe` | 8.19 MB (8,589,824 bytes) |
| `Desktop Automation Studio_0.1.0_x64-setup.exe` | 3.30 MB (3,460,059 bytes) |

Release workflow, manual run on this branch (run 51928749218, nothing published). It ran
before the last Phase 4 changes were merged, which is why its Windows figures are slightly
below the local build above:

| OS | Installer | Size | Executable |
|---|---|---|---|
| Windows x64 | NSIS `…_x64-setup.exe` | 3.28 MB | 8.15 MB |
| macOS universal (Apple silicon + Intel) | `…_universal.dmg` | 8.22 MB | 15.87 MB (7.54 MB arm64 + 8.32 MB x64) |
| Linux x64 | `…_amd64.deb` | 4.86 MB | 9.97 MB |
| Linux x64 | `…_amd64.AppImage` | 79.65 MB | same executable |

The AppImage is large because that format carries its own copy of WebKitGTK and its libraries;
the `.deb` uses the system's. Only the Windows installer has a budget.

The release workflow has since stopped building the Linux installers (only Windows and macOS
are released for now); the Linux rows are from that earlier run.

Frontend chunks (gzip): initial `index` 75.2 KB; lazy: editor 92.2 KB, browser-preview mock
16.1 KB, history 5.6 KB, settings 2.8 KB, templates 2.0 KB, three shared helpers 1.4 KB.

## Benchmarks

[Criterion](https://github.com/criterion-rs/criterion.rs) benchmarks for the hot paths live in
[`benches/`](../benches). That package is **not** a workspace member, so criterion is never
compiled by `cargo test --workspace`, Clippy, CI or the release build.

```sh
cd benches
cargo bench                      # everything, about 3 minutes
cargo bench --bench engine       # expressions and the executor
cargo bench --bench store -- history_10k
```

They are built with the application's own optimisation settings (`opt-level = "s"`, fat LTO),
and the store benchmarks use a real database file in WAL mode, not an in-memory one.

Results on the machine above (median):

| Benchmark | Time |
|---|---|
| **Expressions** | |
| Parse and evaluate a condition (`a > 1024 && !b && lower(c) == "jpg"`) | 5.2 µs |
| Evaluate the same condition, already parsed | 0.64 µs |
| Render a template with 4 placeholders | 17.1 µs |
| Render plain text (no placeholder) | 0.09 µs |
| Render a node's settings (5 templated fields) | 20.2 µs |
| **Engine** | |
| Validate and plan a 50-node workflow | 149 µs |
| Run a 50-node workflow of built-in nodes (if, filter, set variable, log) | 3.40 ms |
| **Store** | |
| Record one run with 50 node records (one transaction) | 1.24 ms |
| History, 10,000 runs: first page of 50 | 92 µs |
| History, 10,000 runs: page of 50 for one workflow | 112 µs |
| History, 10,000 runs: full-text filter, two common words (1,125 matches) | 2.27 ms |
| History, 10,000 runs: full-text filter on an error text (125 matches) | 0.68 ms |
| Global search over 10,000 runs | 1.36 ms |
| One run with its node records and log | 46 µs |
| History statistics (count, size) | 0.55 ms |
| Save a 50-node workflow | 0.47 ms |
| Load a 50-node workflow | 0.21 ms |
| List 101 workflows | 0.16 ms |

Nothing here needed fixing: the engine's own overhead is about 70 µs per node, far below what
any real step (a file operation, a process, a request) costs, and every history query stays under
3 ms at 10,000 runs, which the default retention never reaches per workflow.

Two things worth knowing if these ever matter: an expression is parsed again on every evaluation
(parsing is 8/9 of the cost of a small condition), and a placeholder that reads a large value
(`{{ len(input.files) }}`) copies that value before using it.

## Measurement scripts

All in [`scripts/`](../scripts). The PowerShell scripts run in Windows PowerShell 5.1 and
PowerShell 7 and need a release build first:

```powershell
pnpm tauri build --bundles nsis
```

| Script | What it measures |
|---|---|
| `scripts/bundle-size.mjs` | Gzip size of every JS chunk of `dist/`; fails when the initial JS is over 200 KB. Any OS; used by CI. |
| `scripts/measure-size.ps1` | Release executable and NSIS installer against their budgets (Windows). |
| `scripts/release-sizes.sh` | The same for every OS's installers; used by `release.yml`. |
| `scripts/measure-startup.ps1` | Process start → window → first paint → content, over several runs (Windows). |
| `scripts/measure-idle.ps1` | RAM and CPU of the whole process tree in tray mode with a folder watch and a schedule armed (Windows). |
| `scripts/measure-idle.sh` | RAM and CPU of the process tree on Linux and macOS. **Not run yet on a real desktop**; see below. |

```powershell
node scripts/bundle-size.mjs
```

```powershell
powershell -ExecutionPolicy Bypass -File scripts\measure-size.ps1
```

```powershell
powershell -ExecutionPolicy Bypass -File scripts\measure-startup.ps1 -Runs 6
```

```powershell
powershell -ExecutionPolicy Bypass -File scripts\measure-idle.ps1
```

How they work, and what to keep in mind:

- **Start-up** times count from the process creation time recorded by Windows. The script starts
  the app with `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=9333` and reads the
  page's own paint timings (first and largest contentful paint) through that port; "usable" is
  the largest contentful paint, when the workflow list is on screen. A normally started app has
  no debug port. The first run after a reboot is slower than these warm-cache runs and cannot be
  automated; the script lists every run so the first can be compared.
- **Idle** needs workflows with triggers: the script creates two enabled ones (a folder watch and
  a schedule) with `das-seed`, a small tool in `benches/` that writes workflows through the
  store's own code. It waits 30 s, then samples for 60 s.
- **Your own data is not touched by either script.** Both start the application with
  `DAS_DATA_DIR` set to a new temporary folder (see below) and delete that folder afterwards;
  the start-up script uses an empty database, so none of your workflows is armed, caught up or
  killed half-way. Both refuse to run while the application is open, because it is
  single-instance, and both stop the started process at once if it did not open its database in
  the temporary folder, which is what an executable built before the override existed would do.
- A start-up run whose paint times the page did not report is an error, not a result. That
  happens when the window cannot paint: locked screen, covered or minimised window,
  disconnected remote session.
- On Linux the idle script reads CPU time from `/proc/<pid>/stat` (10 ms steps); `ps` there
  counts whole seconds, which cannot show a budget of 0.3 s per minute. macOS keeps `ps`,
  which reports hundredths.
- CPU is the CPU time the process tree used during the sample, as a share of one core.

### Another data folder: `DAS_DATA_DIR`

The application keeps its database in the platform's data folder for the signed-in user. Setting
the environment variable `DAS_DATA_DIR` to an absolute path before starting it makes it use
that folder instead (created if missing); Settings → Storage shows the folder in use. It exists
for measurements and experiments. A relative path stops the start with an error instead of
falling back to the real folder.

Two things do not follow the variable, so keep them in mind when using it by hand:

- **Single instance.** There is still one instance per user. Starting the application while
  another one runs brings that one forward, whatever folder either was given.
- **Launch at login.** The login entry starts the application without the variable, on the real
  data. Switching "Launch at login" on in an instance started with `DAS_DATA_DIR` therefore
  registers a normal start, not a start on that folder.

The helper tests are `scripts/tests/common.tests.ps1` and `scripts/tests/measure-idle-test.sh`;
CI runs both in the `frontend` job.

## Where CI enforces the budgets

- **Every pull request** (`ci.yml`, `frontend` job): `node scripts/bundle-size.mjs` after the
  production build. It costs under a second and fails above 200 KB gzip of initial JS.
- **Release builds** (`release.yml`): a release build with fat LTO takes 5–12 minutes per OS, so
  pull requests do not pay for one. The workflow runs on a `v*` tag or by hand
  (Actions → Release → Run workflow, on any branch); a manual run only builds, keeps the
  installers as workflow artifacts for 14 days and publishes nothing. Every run writes the sizes
  to the job summary and fails when the Windows installer is over 10 MB or the Windows executable
  over 12 MB (a tripwire set above today's 8.1 MB).
- **Idle RAM, idle CPU and start-up** are not enforced in CI: hosted runners have no tray, no
  WebView2 start-up comparable to a desktop, and noisy timing. They are measured with the scripts
  above before a release.

## Not measured

- Idle RAM, idle CPU and start-up on macOS and Linux. `scripts/measure-idle.sh` is written for
  them but has not been run on a real desktop session.
- A truly cold start (first start after a reboot).
- Idle cost with an "app started or closed" trigger enabled (the one trigger that polls).
