#!/usr/bin/env bash
# The same full verification suite runs locally and in CI.
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."

run() {
    printf '\n==> %s\n' "$*"
    "$@"
}

for tool in cargo git rg python3 uv zig; do
    if ! command -v "$tool" >/dev/null; then
        printf 'verify: required tool not found: %s\n' "$tool" >&2
        exit 1
    fi
done

required_zig=0.15.2
zig_version=$(zig version)
if [[ $zig_version != "$required_zig" ]]; then
    printf 'verify: Zig %s required, found %s on PATH\n' "$required_zig" "$zig_version" >&2
    exit 1
fi

# Den resolves local paths. Start fixtures from the real temp root too, so
# path assertions don't depend on macOS's /var alias (or a symlinked TMPDIR).
export TMPDIR
TMPDIR=$(python3 -c 'from pathlib import Path; import tempfile; print(Path(tempfile.gettempdir()).resolve(strict=True))')

run cargo fmt --all -- --check
run cargo clippy --locked --all-targets -- -D warnings
run cargo test --locked
run cargo build --locked --bin den

target_dir=$(cargo metadata --locked --no-deps --format-version 1 | python3 -c \
    'import json, sys; print(json.load(sys.stdin)["target_directory"])')
binary="$target_dir/debug/den"
run python3 scripts/smoke-pty.py "$binary"
run python3 scripts/lsp-pty.py "$binary"
if [[ -n ${DEN_VERIFY_ARTIFACTS:-} ]]; then
    set -- --artifacts "$DEN_VERIFY_ARTIFACTS"
else
    set --
fi
run uv run --no-project --locked --python "$(command -v python3)" scripts/replay-pty.py --binary "$binary" "$@"
run git diff --check
run git diff --cached --check
printf '\nDen verification passed.\n'
