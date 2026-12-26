#!/usr/bin/env bash
# Idle RAM and CPU of the application's whole process tree on Linux and macOS.
# The Windows version is scripts/measure-idle.ps1.
#
#   bash scripts/measure-idle.sh [--pid PID | --exe PATH] [--settle 30] [--sample 60]
#
# With --exe (default: target/release/desktop-automation-studio) it starts the binary with
# --background on a new temporary data folder (DAS_DATA_DIR), measures and stops it again. Your
# own workflows and history are not read or written. When target/release/das-seed exists (built
# with `cargo build --release --bin das-seed` in benches/), the temporary folder gets one
# folder-watch and one schedule workflow, so the triggers are armed as in the Windows script;
# without it nothing is armed, and the output says so.
#
# With --pid it measures an instance you started yourself, with whatever it has loaded (for
# example one whose window you closed to the tray). Nothing is started or stopped.
#
# CPU time comes from /proc/<pid>/stat on Linux (clock ticks, usually 10 ms) and from `ps` on
# macOS (10 ms). `ps` on Linux counts whole seconds, which is useless against a budget of 0.3 s
# per minute.
#
# Budgets (docs/PLAN.md): resident memory of the tree <= 30 MB, CPU <= 0.5 % of one core.
# Exit code 1 when one is missed. Tests: scripts/tests/measure-idle-test.sh.
set -euo pipefail

PROC_ROOT=${PROC_ROOT:-/proc}

# The process and all its descendants, one PID per line.
tree() {
  local frontier="$1" all="$1" children
  while [ -n "$frontier" ]; do
    children=""
    for parent in $frontier; do
      children="$children $(pgrep -P "$parent" 2>/dev/null | tr '\n' ' ')"
    done
    frontier=$(echo "$children" | xargs)
    all="$all $frontier"
  done
  echo "$all" | xargs -n1
}

# CPU time of the given PIDs in seconds, from the user and system tick counts in
# $PROC_ROOT/<pid>/stat. A process that has just exited counts as nothing.
#   cpu_seconds_proc <ticks per second> <pid>...
cpu_seconds_proc() {
  local hz=$1 ticks=0 pid line fields
  shift
  for pid in "$@"; do
    line=$(cat "$PROC_ROOT/$pid/stat" 2>/dev/null) || continue
    # The second field is the program name in brackets and may itself contain spaces and
    # brackets: count from the last ')'. After it, utime and stime are fields 12 and 13.
    read -r -a fields <<<"${line##*) }"
    ticks=$((ticks + ${fields[11]:-0} + ${fields[12]:-0}))
  done
  awk -v t="$ticks" -v hz="$hz" 'BEGIN { printf "%.2f\n", t / hz }'
}

# CPU time of the given PIDs in seconds, from `ps` ([dd-]hh:mm:ss or mm:ss.cc). For macOS.
cpu_seconds_ps() {
  local pids
  pids=$(echo "$@" | tr ' ' ',')
  ps -o time= -p "$pids" 2>/dev/null | awk '
    {
      n = split($1, t, /[-:]/)
      s = 0
      for (i = 1; i <= n; i++) s = s * 60 + t[i]
      if (n == 4) s = t[1] * 86400 + t[2] * 3600 + t[3] * 60 + t[4]
      cpu += s
    }
    END { printf "%.2f\n", cpu }'
}

# Resident memory of the given PIDs in KiB.
rss_kb() {
  local pids
  pids=$(echo "$@" | tr ' ' ',')
  ps -o rss= -p "$pids" 2>/dev/null | awk '{ rss += $1 } END { printf "%d\n", rss }'
}

# "<resident KiB> <CPU seconds>" for the tree under $1.
snapshot() {
  local pids
  # shellcheck disable=SC2046
  set -- $(tree "$1")
  pids="$*"
  # shellcheck disable=SC2086
  if [ -r "$PROC_ROOT/self/stat" ]; then
    echo "$(rss_kb $pids) $(cpu_seconds_proc "$(getconf CLK_TCK)" $pids)"
  else
    echo "$(rss_kb $pids) $(cpu_seconds_ps $pids)"
  fi
}

# Writes a workflow with one trigger and one log step.   trigger_workflow <file> <id> <type> <config json>
trigger_workflow() {
  cat >"$1" <<JSON
{
  "id": "$2", "name": "Measure: $2", "description": "Created by scripts/measure-idle.sh.", "enabled": true,
  "nodes": [
    { "id": "trigger", "type": "$3", "name": "Trigger", "config": $4, "position": { "x": 0, "y": 0 } },
    { "id": "log", "type": "util.log", "name": "Log", "config": { "message": "fired" }, "position": { "x": 260, "y": 0 } }
  ],
  "edges": [{ "id": "trigger:out->log:in", "source": "trigger", "target": "log" }]
}
JSON
}

main() {
  local pid="" exe="target/release/desktop-automation-studio" settle=30 sample=60
  local ram_budget_kb=$((30 * 1024)) started=0 armed="whatever the running instance has enabled" work=""
  while [ $# -gt 0 ]; do
    case "$1" in
      --pid) pid=$2; shift ;;
      --exe) exe=$2; shift ;;
      --settle) settle=$2; shift ;;
      --sample) sample=$2; shift ;;
      *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
    shift
  done

  if [ -z "$pid" ]; then
    [ -x "$exe" ] || { echo "$exe not found; build with: pnpm tauri build" >&2; exit 2; }
    if pgrep -x desktop-automation-studio >/dev/null 2>&1; then
      echo "the application is already running; quit it first (it is single-instance) or use --pid" >&2
      exit 2
    fi
    work=$(mktemp -d "${TMPDIR:-/tmp}/das-measure-XXXXXX")
    mkdir -p "$work/data" "$work/watched"
    local seed
    seed="$(dirname "$exe")/das-seed"
    if [ -x "$seed" ]; then
      trigger_workflow "$work/watch.json" measure-watch trigger.file_watch "{ \"path\": \"$work/watched\" }"
      trigger_workflow "$work/schedule.json" measure-schedule trigger.schedule \
        '{ "mode": "interval", "every": 12, "unit": "hours" }'
      "$seed" "$work/data/automation.sqlite3" "$work/watch.json" "$work/schedule.json"
      armed="one folder watch and one schedule"
    else
      armed="none ($seed not built)"
    fi
    # Anything the application writes from here on is newer than this file.
    touch "$work/started"
    sleep 1
    DAS_DATA_DIR="$work/data" "$exe" --background &
    pid=$!
    started=1
    # shellcheck disable=SC2064
    trap "kill $pid 2>/dev/null || true; sleep 1; rm -rf '$work'" EXIT
    # An executable built before DAS_DATA_DIR existed would be running on the real data.
    local waited=0
    until [ -n "$(find "$work/data" -newer "$work/started" -name 'automation.sqlite3*' 2>/dev/null)" ]; do
      waited=$((waited + 1))
      if [ "$waited" -gt 50 ]; then
        echo "the application did not open its database in $work/data: this build ignores DAS_DATA_DIR; stopped" >&2
        exit 2
      fi
      sleep 0.2
    done
  fi

  sleep "$settle"
  kill -0 "$pid" 2>/dev/null || { echo "the application is not running" >&2; exit 2; }
  local cpu_before cpu_after rss rss_sum=0 rss_max=0 rss_avg count
  read -r _ cpu_before < <(snapshot "$pid")
  for _ in $(seq "$sample"); do
    sleep 1
    read -r rss cpu_after < <(snapshot "$pid")
    rss_sum=$((rss_sum + rss))
    [ "$rss" -gt "$rss_max" ] && rss_max=$rss
  done
  rss_avg=$((rss_sum / sample))
  count=$(tree "$pid" | wc -l | tr -d ' ')

  awk -v avg="$rss_avg" -v max="$rss_max" -v a="$cpu_before" -v b="$cpu_after" -v s="$sample" \
    -v n="$count" -v started="$started" -v armed="$armed" 'BEGIN {
      printf "processes in tree : %d%s\n", n, started ? " (started with --background)" : ""
      printf "triggers armed    : %s\n", armed
      printf "resident memory   : %.2f MB average, %.2f MB max\n", avg / 1024, max / 1024
      printf "cpu               : %.2f s in %d s = %.3f %% of one core\n", b - a, s, 100 * (b - a) / s
    }'
  local cpu_over
  cpu_over=$(awk -v a="$cpu_before" -v b="$cpu_after" -v s="$sample" 'BEGIN { print (100 * (b - a) / s > 0.5) ? 1 : 0 }')
  if [ "$rss_avg" -gt "$ram_budget_kb" ] || [ "$cpu_over" -eq 1 ]; then
    echo "idle budget missed (RAM <= 30 MB, CPU <= 0.5 %)" >&2
    exit 1
  fi
}

# Run only when executed, so the tests can source the functions.
if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  main "$@"
fi
