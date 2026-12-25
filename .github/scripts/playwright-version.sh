#!/usr/bin/env bash
# Prints the Playwright version pinned in pnpm-lock.yaml (used as the browser cache key),
# so the key can be computed before dependencies are installed.
set -euo pipefail
version=$(sed -n "s/^  '@playwright\/test@\([0-9][^']*\)':\$/\1/p" pnpm-lock.yaml | head -n 1)
if [ -z "$version" ]; then
  echo "Could not find @playwright/test in pnpm-lock.yaml" >&2
  exit 1
fi
echo "$version"
