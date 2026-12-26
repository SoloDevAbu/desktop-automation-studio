#!/usr/bin/env bash
# Reports the size of the release executable and of every installer under target/, and fails
# when a budget is exceeded. Works on Linux, macOS and Windows (Git Bash); used by release.yml.
# The PowerShell twin for local use on Windows is scripts/measure-size.ps1.
#
#   bash scripts/release-sizes.sh [--summary] [--stage DIR] [--target-dir target]
#
#   --summary   also write the table to $GITHUB_STEP_SUMMARY
#   --stage DIR copy the installers into DIR (for upload as artifacts)
#
# Budgets (bytes) come from the environment, with the documented values as defaults:
#   WINDOWS_INSTALLER_BUDGET  10 MiB  NSIS installer (docs/PLAN.md)
#   WINDOWS_EXE_BUDGET        12 MiB  release executable on Windows
set -euo pipefail

target=target
summary=0
stage=""
while [ $# -gt 0 ]; do
  case "$1" in
    --summary) summary=1 ;;
    --stage) stage=$2; shift ;;
    --target-dir) target=$2; shift ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
  shift
done

installer_budget=${WINDOWS_INSTALLER_BUDGET:-10485760}
exe_budget=${WINDOWS_EXE_BUDGET:-12582912}

mb() { awk -v b="$1" 'BEGIN { printf "%.2f MB", b / 1048576 }'; }
size_of() { wc -c <"$1" | tr -d ' '; }

rows=()
fail=0
note() { # note <kind> <file> <bytes> <budget or empty>
  local verdict="—"
  if [ -n "$4" ]; then
    if [ "$3" -gt "$4" ]; then
      verdict="**over** $(mb "$4")"
      fail=1
      echo "::error::$1 $(basename "$2") is $(mb "$3"), over the $(mb "$4") budget."
    else
      verdict="within $(mb "$4")"
    fi
  fi
  rows+=("| $1 | \`$(basename "$2")\` | $(mb "$3") | $3 | $verdict |")
  echo "$1: $(mb "$3") ($3 bytes)  $2"
}

# The executable: target/release/ or target/<triple>/release/ (a universal macOS build has one
# per architecture plus the merged one).
found_exe=0
while IFS= read -r file; do
  found_exe=1
  budget=""
  case "$file" in *.exe) budget=$exe_budget ;; esac
  note "executable" "$file" "$(size_of "$file")" "$budget"
done < <(find "$target" -maxdepth 3 -type f \
  \( -name 'desktop-automation-studio' -o -name 'desktop-automation-studio.exe' \) \
  -path '*release/*' ! -path '*/deps/*' ! -path '*/bundle/*' | sort)

found_installer=0
installers=()
while IFS= read -r file; do
  found_installer=1
  installers+=("$file")
  budget=""
  case "$file" in *.exe) budget=$installer_budget ;; esac
  note "installer" "$file" "$(size_of "$file")" "$budget"
done < <(find "$target" -path '*/release/bundle/*' -type f \
  ! -path '*/bundle/appimage/tools/*' \
  \( -name '*-setup.exe' -o -name '*.dmg' -o -name '*.AppImage' -o -name '*.deb' \) | sort)

if [ "$found_exe" -eq 0 ]; then
  echo "::error::No release executable found under $target."
  fail=1
fi
if [ "$found_installer" -eq 0 ]; then
  echo "::error::No installers were produced under $target."
  fail=1
fi

if [ "$summary" -eq 1 ] && [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
  {
    echo "### Release sizes ($(uname -s))"
    echo
    echo "| Kind | File | Size | Bytes | Budget |"
    echo "|---|---|---:|---:|---|"
    printf '%s\n' "${rows[@]}"
    echo
  } >>"$GITHUB_STEP_SUMMARY"
fi

if [ -n "$stage" ] && [ "$found_installer" -eq 1 ]; then
  mkdir -p "$stage"
  cp "${installers[@]}" "$stage/"
fi

exit "$fail"
