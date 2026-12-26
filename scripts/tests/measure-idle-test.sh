#!/usr/bin/env bash
# Tests the parts of scripts/measure-idle.sh that do arithmetic on what the system reports.
#
#   bash scripts/tests/measure-idle-test.sh
set -euo pipefail
cd "$(dirname "$0")/../.."

fake=$(mktemp -d)
trap 'rm -rf "$fake"' EXIT
export PROC_ROOT="$fake"
# shellcheck source=scripts/measure-idle.sh
. scripts/measure-idle.sh

failures=0
check() {
  if [ "$2" = "$3" ]; then
    echo "ok    $1"
  else
    echo "FAIL  $1: expected $3, got $2"
    failures=$((failures + 1))
  fi
}

# /proc/<pid>/stat as Linux writes it: utime and stime are fields 14 and 15, in clock ticks.
stat_line() { # <pid> <name in brackets> <utime> <stime>
  mkdir -p "$fake/$1"
  echo "$1 $2 S 1 $1 $1 0 -1 4194304 900 0 3 0 $3 $4 0 0 20 0 9 0 12345 1000000 2000 18446744073709551615" >"$fake/$1/stat"
}
stat_line 100 "(desktop-automat)" 7 5
stat_line 101 "(WebKitWebProces)" 30 0
# A name with spaces and brackets must not shift the fields.
stat_line 102 "(Web Content) (x)" 2 1

check "one process, 12 ticks at 100 per second" "$(cpu_seconds_proc 100 100)" "0.12"
check "a tree is summed"                         "$(cpu_seconds_proc 100 100 101 102)" "0.45"
check "another tick rate"                        "$(cpu_seconds_proc 250 101)" "0.12"
check "a name with spaces and brackets"          "$(cpu_seconds_proc 100 102)" "0.03"
check "a process that is gone counts as nothing" "$(cpu_seconds_proc 100 100 999)" "0.12"
# The point of reading ticks: 0.3 s per minute is the budget, and it must be visible.
stat_line 100 "(desktop-automat)" 20 15
check "a change of 0.23 s is seen"               "$(cpu_seconds_proc 100 100)" "0.35"

file="$fake/workflow.json"
trigger_workflow "$file" measure-watch trigger.file_watch '{ "path": "/tmp/in" }'
if command -v node >/dev/null 2>&1; then
  check "the workflow file is valid JSON with its trigger" \
    "$(node -e 'const w=JSON.parse(require("fs").readFileSync(process.argv[1],"utf8"));console.log(w.enabled, w.nodes[0].type, w.nodes[0].config.path)' "$file")" \
    "true trigger.file_watch /tmp/in"
fi

[ "$failures" -eq 0 ] || { echo "$failures case(s) failed"; exit 1; }
echo "measure-idle.sh computes as intended"
