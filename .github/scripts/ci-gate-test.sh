#!/usr/bin/env bash
# Tests the `ci-ok` gate of .github/workflows/ci.yml: extracts the script of its "Check results"
# step and runs it against job results that must pass and that must block the merge. Then checks
# a few rules of the workflow files (path filters, who may publish a release).
#
#   bash .github/scripts/ci-gate-test.sh
#
# The frontend job runs it; any change under .github/ selects that job. Needs only bash, grep,
# sed and awk.
set -euo pipefail
cd "$(dirname "$0")/../.."

gate=$(mktemp)
trap 'rm -f "$gate"' EXIT
# Everything after the `run: |` of the last job (ci-ok), with the YAML indentation removed.
awk '/^  ci-ok:/ { in_job = 1 } in_job && found { print } in_job && /^        run: \|/ { found = 1 }' \
  .github/workflows/ci.yml | sed 's/^          //' >"$gate"
grep -q 'check changes' "$gate" || { echo "could not extract the gate script from ci.yml" >&2; exit 2; }

failures=0
# expect <pass|block> <description> <changes> <want frontend> <want rust> <frontend> <rust-lint> <rust-test>
expect() {
  local want=$1 name=$2 status=0
  RESULTS="{}" CHANGES=$3 WANT_FRONTEND=$4 WANT_RUST=$5 FRONTEND=$6 RUST_LINT=$7 RUST_TEST=$8 \
    bash -e "$gate" >/dev/null 2>&1 || status=$?
  local got=pass
  [ "$status" -eq 0 ] || got=block
  if [ "$got" = "$want" ]; then
    echo "ok    $want  $name"
  else
    echo "FAIL  expected $want, got $got: $name"
    failures=$((failures + 1))
  fi
}

expect pass  "everything ran and succeeded"               success true  true  success success success
expect pass  "docs only: every build job skipped"         success false false skipped skipped skipped
expect pass  "Rust only: frontend skipped"                success false true  skipped success success
expect pass  "frontend only: Rust jobs skipped"           success true  false success skipped skipped
expect pass  "not a pull request (filter says run all)"   success true  true  success success success
expect block "a job never got a runner (abandoned)"       success false true  skipped success abandoned
expect block "a matrix job was cancelled"                 success true  true  success success cancelled
expect block "a job failed"                               success true  true  failure success success
expect block "lint failed, tests fine"                    success false true  skipped failure success
expect block "selected jobs came back skipped"            success true  true  success skipped skipped
expect block "frontend selected but skipped"              success true  false skipped skipped skipped
expect block "unselected job ran and failed"              success false true  failure success success
expect block "changes failed"                             failure ""    ""    skipped skipped skipped
expect block "changes cancelled"                          cancelled ""  ""    skipped skipped skipped
expect block "changes abandoned"                          abandoned ""  ""    skipped skipped skipped
expect block "filter gave no answer, jobs skipped"        success ""    ""    skipped skipped skipped
expect pass  "filter gave no answer, jobs succeeded"      success ""    ""    success success success
expect block "a result is missing"                        success true  true  success success ""

# Rules in the workflow files that are easy to break without noticing.
# rule <description> <file> <extended regex that must match a line>
rule() {
  if grep -Eq -- "$3" "$2"; then
    echo "ok    rule   $1"
  else
    echo "FAIL  rule   $1 ($2)"
    failures=$((failures + 1))
  fi
}
# filter_lists <filter name> <path>: the path is listed under that filter in ci.yml.
filter_lists() {
  awk -v name="$1:" -v path="- '$2'" '
    $1 == name { inside = 1; next }
    inside && $1 ~ /^[a-z_-]+:$/ { inside = 0 }
    inside && index($0, path) { found = 1 }
    END { exit found ? 0 : 1 }' .github/workflows/ci.yml
}
for filter in frontend rust; do
  if filter_lists "$filter" 'templates/**'; then
    echo "ok    rule   templates/** is in the $filter path filter"
  else
    echo "FAIL  rule   templates/** is missing from the $filter path filter"
    failures=$((failures + 1))
  fi
done
rule "only a pushed v* tag publishes a release" .github/workflows/release.yml \
  "^    if: github\.event_name == 'push' && github\.ref_type == 'tag' && startsWith\(github\.ref_name, 'v'\)$"
rule "release builds run with a read-only token" .github/workflows/release.yml \
  "^  contents: read$"

[ "$failures" -eq 0 ] || { echo "$failures case(s) failed"; exit 1; }
echo "the gate and the workflow rules behave as intended"
