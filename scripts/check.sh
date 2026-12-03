#!/usr/bin/env bash
# Shared read-only validation entry point for CI and release preparation.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

check="${1:-all}"
if (( $# > 1 )); then
    echo "Usage: bash scripts/check.sh [all|fmt|check|test|clippy|package|installers]" >&2
    exit 2
fi

case "$check" in
    all)
        for lane in fmt check test clippy package installers; do
            bash scripts/check.sh "$lane"
        done
        ;;
    fmt)
        cargo fmt --all --check
        ;;
    check)
        cargo check --workspace --locked
        ;;
    test)
        # Discover release-helper tests as new helpers are added.
        python3 -B -m unittest discover -s scripts -p 'test_*.py'
        # Serial invocation is documented in docs/src/parquet-import.md; tests
        # also exercise process-global configuration and native HDF5 state.
        cargo test --workspace --locked -- --test-threads=1
        ;;
    clippy)
        cargo clippy --workspace --all-targets --locked -- -D warnings
        ;;
    package)
        python3 scripts/check_packaged_source.py
        ;;
    installers)
        python3 -B -m unittest discover -s tests -p test_install_sh.py
        ;;
    *)
        echo "Unknown check: $check" >&2
        echo "Usage: bash scripts/check.sh [all|fmt|check|test|clippy|package|installers]" >&2
        exit 2
        ;;
esac
