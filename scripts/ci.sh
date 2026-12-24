#!/usr/bin/env bash
set -Eeuo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

STRICT_QUALITY="${DAM_STRICT_QUALITY:-0}"
quality_failures=0

run_required() {
    printf '\n==> %s\n' "$1"
    shift
    "$@"
}

run_quality() {
    local label="$1"
    shift
    printf '\n==> Quality check: %s\n' "$label"
    if "$@"; then
        printf '    PASS: %s\n' "$label"
    else
        local status=$?
        if [[ "$STRICT_QUALITY" == "1" ]]; then
            printf '    FAIL: %s (strict quality mode)\n' "$label" >&2
            return "$status"
        fi
        printf '    WARN: %s currently fails on the repository baseline\n' "$label" >&2
        quality_failures=$((quality_failures + 1))
    fi
}

printf 'DAM local CI pipeline (Rust %s)\n' "$(rustc --version)"
run_required 'Unit, integration, and target checks' cargo test --locked --all-targets
run_required 'Documentation build' cargo doc --locked --no-deps

# These gates are reported but remain advisory until the existing repository-wide
# formatting and Clippy debt is cleaned up. Set DAM_STRICT_QUALITY=1 to enforce them.
run_quality 'Rust formatting' cargo fmt --all -- --check
run_quality 'Clippy (all targets, warnings denied)' cargo clippy --locked --all-targets -- -D warnings

if (( quality_failures > 0 )); then
    printf '\nPipeline passed required checks; %d advisory quality check(s) need cleanup.\n' "$quality_failures"
else
    printf '\nAll local CI checks passed.\n'
fi
