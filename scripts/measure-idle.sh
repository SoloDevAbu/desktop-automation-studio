#!/usr/bin/env bash
# Idle RAM and CPU of the application's whole process tree on Linux and macOS.
# The Windows version, which also sets up the triggers, is scripts/measure-idle.ps1.
#
#   bash scripts/measure-idle.sh [--pid PID | --exe PATH] [--settle 30] [--sample 60]
#
# With --pid it measures a running instance (for example one whose window you closed to the
# tray). With --exe (default: target/release/desktop-automation-studio) it starts the binary
# with --background, measures and stops it again. Enable a folder-watch and a schedule workflow
# in the application beforehand to measure with triggers armed.
#
# Budgets (docs/PLAN.md): resident memory of the tree <= 30 MB, CPU <= 0.5 % of one core.
# Exit code 1 when one is missed.
set -euo pipefail

pid=""
exe="target/release/desktop-automation-studio"
settle=30
sample=60
ram_budget_kb=$((30 * 1024))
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

started=0
if [ -z "$pid" ]; then
  [ -x "$exe" ] || { echo "$exe not found; build with: pnpm tauri build" >&2; exit 2; }
  "$exe" --background &
  pid=$!
  started=1
  trap 'kill "$pid" 2>/dev/null || true' EXIT
fi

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

# Sum of resident memory in KiB and of CPU time in seconds over the tree.
snapshot() {
  local pids
  pids=$(tree "$pid" | paste -sd, -)
  ps -o rss=,time= -p "$pids" | awk '
    {
      rss += $1
      n = split($2, t, /[-:]/)          # [dd-]hh:mm:ss or mm:ss(.cc)
      s = 0
      for (i = 1; i <= n; i++) s = s * 60 + t[i]
      if (n == 4) s = t[1] * 86400 + t[2] * 3600 + t[3] * 60 + t[4]
      cpu += s
    }
    END { printf "%d %.2f\n", rss, cpu }'
}

sleep "$settle"
kill -0 "$pid" 2>/dev/null || { echo "the application is not running" >&2; exit 2; }
read -r _ cpu_before < <(snapshot)
rss_sum=0
rss_max=0
for _ in $(seq "$sample"); do
  sleep 1
  read -r rss cpu_after < <(snapshot)
  rss_sum=$((rss_sum + rss))
  [ "$rss" -gt "$rss_max" ] && rss_max=$rss
done
rss_avg=$((rss_sum / sample))

awk -v avg="$rss_avg" -v max="$rss_max" -v a="$cpu_before" -v b="$cpu_after" -v s="$sample" \
  -v n="$(tree "$pid" | wc -l | tr -d ' ')" -v started="$started" 'BEGIN {
    printf "processes in tree : %d%s\n", n, started ? " (started with --background)" : ""
    printf "resident memory   : %.2f MB average, %.2f MB max\n", avg / 1024, max / 1024
    printf "cpu               : %.2f s in %d s = %.3f %% of one core\n", b - a, s, 100 * (b - a) / s
  }'
cpu_over=$(awk -v a="$cpu_before" -v b="$cpu_after" -v s="$sample" 'BEGIN { print (100 * (b - a) / s > 0.5) ? 1 : 0 }')
if [ "$rss_avg" -gt "$ram_budget_kb" ] || [ "$cpu_over" -eq 1 ]; then
  echo "idle budget missed (RAM <= 30 MB, CPU <= 0.5 %)" >&2
  exit 1
fi
