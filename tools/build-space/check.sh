#!/bin/sh
# From the Cargo checkout root. Pass a fresh work path and zero or more archive roots.
set -eu
work=${1:?provide a new absolute work directory}
shift
case "$work" in
  /*) ;;
  *) echo "expected absolute work directory" >&2; exit 2 ;;
esac
mkdir "$work"
export CARGO_HOME="$work/home" CARGO_NET_OFFLINE=true CARGO_TARGET_DIR="$work/target"
export CARGO_BUILD_BUILD_DIR="$work/intermediate"
for bin in cargo rustc; do
    version=$("$bin" --version)
    echo "$version"
    case "$version" in
        "$bin 1.101.0 "*) ;;
        *) echo 'expected Rust-Runtime 1.101.0 on PATH' >&2; exit 2 ;;
    esac
done

rustc --edition=2024 --test -O -Dwarnings tools/build-space/unit.rs -o "$work/unit"
"$work/unit"
rustc --edition=2024 -O -Dwarnings tools/build-space/unit.rs -o "$work/probe"
python3 -B tools/build-space/paths.py cargo --probe "$work/probe"
if [ "$#" -eq 0 ]; then
    echo 'module and metadata only; skipped directory source and Cargo CLI' >&2
    exit 0
fi

python3 -B tools/build-space/test_offline.py
python3 -B tools/build-space/offline.py --stage "$work/vendor" "$@" >"$work/missing.sha256"
config=$(python3 -c 'import json, sys; print("source.archives.directory=" + json.dumps(sys.argv[1], ensure_ascii=False))' "$work/vendor")
local_cargo() {
    cargo --config 'source.crates-io.replace-with="archives"' --config "$config" "$@"
}
local_cargo build --locked --offline --release -p cargo --bin cargo
python3 -B tools/build-space/paths.py "$CARGO_TARGET_DIR/release/cargo"
local_cargo test --locked --offline --release -p cargo --test testsuite -- \
    --exact cargo_report::build_space::report_without_building >"$work/cli.log"
cat "$work/cli.log"
grep -F 'test result: ok. 1 passed;' "$work/cli.log" >/dev/null
