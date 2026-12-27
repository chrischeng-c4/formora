#!/usr/bin/env bash
# Run every required check. In CI all lanes run at the same time. Elsewhere they run one
# after the other, because other work needs the machine too, and share a target directory.
# Lanes that run at the same time each have their own, so that they do not wait for one Cargo lock.
# Do not run the script twice at once in one checkout: the runs would replace each other's binaries.
#
# Usage: scripts/verify.sh [lane...]     (default: every lane)
# Lanes: format clippy test features binary consumer_test consumer_clippy consumer_gpu python provenance
#
# VERIFY_TARGET_ROOT  build output root (default: /tmp/cargo-target/<repo>-<checkout>)
# VERIFY_LANES        lanes at the same time (default: all if CI is set, otherwise 1)
# VERIFY_JOBS         compiler jobs for each lane (default: the CPUs divided by the lanes, at most by 3)
# VERIFY_CARGO        program to call in place of cargo, for example one that waits for a free slot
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

at_once="${VERIFY_LANES:-1}"
[ -z "${VERIFY_LANES:-}" ] && [ -n "${CI:-}" ] && at_once=${#lanes[@]}
if ! [[ "$at_once" =~ ^[1-9][0-9]?$ ]]; then
  echo "VERIFY_LANES is not a number from 1 to 99: $at_once" >&2
  exit 64
fi
for lane in "${lanes[@]}"; do
  if [[ "$lane" == *[[:space:]]* || " ${all_lanes[*]} " != *" $lane "* ]]; then
    echo "unknown lane: $lane (known: ${all_lanes[*]})" >&2
    exit 64
  fi
done

cpus="$(getconf _NPROCESSORS_ONLN 2>/dev/null || echo 4)"
jobs=$((cpus / (at_once < 3 ? at_once : 3))); [ "$jobs" -lt 2 ] && jobs=2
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

cargo="${VERIFY_CARGO:-cargo}"
consumer=consumers/material-headless/Cargo.toml

lane_format() {
  "$cargo" fmt --all --check && "$cargo" fmt --manifest-path "$consumer" --check
}
lane_clippy() {
  "$cargo" clippy --locked --workspace --all-features --all-targets -- -D warnings
}
lane_test() {
  "$cargo" test --locked --workspace --all-features
}
# The other lanes build everything together, and Cargo then turns on the features that any
# crate needs. This lane finds a crate or a feature set that does not build alone.
lane_features() {
  "$cargo" check --locked --no-default-features &&
    "$cargo" check --locked --features render &&
    "$cargo" check --locked --features preview &&
    "$cargo" check --locked -p formora-core &&
    "$cargo" check --locked -p formora-audio &&
    "$cargo" check --locked -p formora-game &&
    "$cargo" check --locked -p formora-mesh &&
    "$cargo" check --locked -p formora-anim &&
    "$cargo" check --locked -p formora-media &&
    "$cargo" check --locked -p formora-io &&
    "$cargo" check --locked -p formora-physics &&
    "$cargo" check --locked -p formora-world &&
    "$cargo" check --locked -p formora-plugin &&
    "$cargo" check --locked -p formora-render &&
    "$cargo" check --locked -p formora-render --features render &&
    "$cargo" check --locked -p formora-render --features preview
}
# The default-feature binary, as an agent gets it.
lane_binary() {
  "$cargo" build --locked &&
    "$CARGO_TARGET_DIR/debug/formora" baseline check --root . &&
    "$CARGO_TARGET_DIR/debug/formora" parity check --root . &&
    run_python tools/mcp_smoke.py "$CARGO_TARGET_DIR/debug/formora" &&
    # The test lane has every feature. Some error codes exist only without them.
    "$cargo" test --locked -p formora --test operations every_error_code
}
lane_consumer_test() {
  "$cargo" test --locked --manifest-path "$consumer" --bin formora-material-headless-consumer source_tests
}
lane_consumer_clippy() {
  "$cargo" clippy --locked --manifest-path "$consumer" --all-targets -- -D warnings
}
# Compiles the GPU host. It does not open a GPU.
lane_consumer_gpu() {
  "$cargo" clippy --locked --manifest-path "$consumer" --all-targets --features gpu -- -D warnings
}
lane_python() {
  run_python -m unittest discover -s tools/tests
}
lane_provenance() {
  scripts/check-provenance.sh && run_python scripts/check-licenses.py
}

names=(); pids=()
for lane in "${lanes[@]}"; do
  # Bash 3.2 has no wait -n.
  while [ "$(jobs -rp | wc -l)" -ge "$at_once" ]; do sleep 0.1; done
  (
    export CARGO_TARGET_DIR="$target_root/$([ "$at_once" -eq 1 ] && echo shared || echo "$lane")"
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
