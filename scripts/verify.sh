#!/usr/bin/env bash
# Run every required check. Independent lanes run at the same time, each with its
# own target directory, so that they do not wait for one Cargo lock.
#
# Usage: scripts/verify.sh [lane...]     (default: every lane)
# Lanes: format clippy test features binary consumer_test consumer_clippy consumer_gpu python provenance
#
# VERIFY_TARGET_ROOT  build output root (default: /tmp/cargo-target/<repo>-<checkout>)
# VERIFY_JOBS         compiler jobs for each lane (default: a third of the CPUs)
# VERIFY_PYTHON       Python with tools/requirements-mcp.txt installed (default: uv)
# VERIFY_TOOLCHAIN    Rust toolchain (default: 1.85.0, the declared minimum)
set -uo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root" || exit 1

all_lanes=(format clippy test features binary consumer_test consumer_clippy consumer_gpu python provenance)
lanes=("$@")
[ ${#lanes[@]} -eq 0 ] && lanes=("${all_lanes[@]}")

target_root="${VERIFY_TARGET_ROOT:-/tmp/cargo-target/formora-$(basename "$root")}"
command -v cygpath >/dev/null 2>&1 && target_root="$(cygpath -m "$target_root")"
mkdir -p "$target_root/logs"

cpus="$(getconf _NPROCESSORS_ONLN 2>/dev/null || echo 4)"
jobs=$((cpus / 3)); [ "$jobs" -lt 2 ] && jobs=2
export CARGO_BUILD_JOBS="${VERIFY_JOBS:-$jobs}"

# Put the pinned toolchain first. A Cargo from another installation in PATH can
# otherwise pick up its own rustc, and the minimum version is then not tested.
export RUSTUP_TOOLCHAIN="${VERIFY_TOOLCHAIN:-1.85.0}"
if command -v rustup >/dev/null 2>&1; then
  tool_bin="$(dirname "$(rustup which cargo)")"
  command -v cygpath >/dev/null 2>&1 && tool_bin="$(cygpath -u "$tool_bin")"
  export PATH="$tool_bin:$PATH"
fi

run_python() {
  if [ -n "${VERIFY_PYTHON:-}" ]; then
    "$VERIFY_PYTHON" "$@"
  else
    uv run --no-project --quiet --python 3.12 --with-requirements tools/requirements-mcp.txt python "$@"
  fi
}

consumer=consumers/material-headless/Cargo.toml

lane_format() {
  cargo fmt --all --check && cargo fmt --manifest-path "$consumer" --check
}
lane_clippy() {
  cargo clippy --locked --workspace --all-features --all-targets -- -D warnings
}
lane_test() {
  cargo test --locked --workspace --all-features
}
# The other lanes build everything together, and Cargo then turns on the features that any
# crate needs. This lane finds a crate or a feature set that does not build alone.
lane_features() {
  cargo check --locked --no-default-features &&
    cargo check --locked --features render &&
    cargo check --locked --features preview &&
    cargo check --locked -p formora-core &&
    cargo check --locked -p formora-mesh &&
    cargo check --locked -p formora-render &&
    cargo check --locked -p formora-render --features render &&
    cargo check --locked -p formora-render --features preview
}
# The default-feature binary, as an agent gets it.
lane_binary() {
  cargo build --locked &&
    "$CARGO_TARGET_DIR/debug/formora" baseline check --root . &&
    "$CARGO_TARGET_DIR/debug/formora" parity check --root . &&
    run_python tools/mcp_smoke.py "$CARGO_TARGET_DIR/debug/formora" &&
    # The test lane has every feature. Some error codes exist only without them.
    cargo test --locked -p formora --test operations every_error_code
}
lane_consumer_test() {
  cargo test --locked --manifest-path "$consumer" --bin formora-material-headless-consumer source_tests
}
lane_consumer_clippy() {
  cargo clippy --locked --manifest-path "$consumer" --all-targets -- -D warnings
}
# Compiles the GPU host. It does not open a GPU.
lane_consumer_gpu() {
  cargo clippy --locked --manifest-path "$consumer" --all-targets --features gpu -- -D warnings
}
lane_python() {
  run_python -m unittest discover -s tools/tests
}
lane_provenance() {
  scripts/check-provenance.sh && run_python scripts/check-licenses.py
}

names=(); pids=()
for lane in "${lanes[@]}"; do
  if ! declare -F "lane_$lane" >/dev/null; then
    echo "unknown lane: $lane (known: ${all_lanes[*]})" >&2
    exit 64
  fi
  (
    export CARGO_TARGET_DIR="$target_root/$lane"
    started=$SECONDS
    "lane_$lane" >"$target_root/logs/$lane.log" 2>&1
    status=$?
    echo $((SECONDS - started)) >"$target_root/logs/$lane.seconds"
    exit $status
  ) &
  names+=("$lane"); pids+=($!)
done

failed=0
for i in "${!pids[@]}"; do
  lane="${names[$i]}"
  if wait "${pids[$i]}"; then
    result=passed
  else
    result=FAILED; failed=1
  fi
  printf '%-15s %-7s %ss\n' "$lane" "$result" "$(cat "$target_root/logs/$lane.seconds" 2>/dev/null)"
  if [ "$result" = FAILED ]; then
    echo "--- last lines of $target_root/logs/$lane.log"
    tail -n 60 "$target_root/logs/$lane.log"
    echo "---"
  fi
done
exit $failed
