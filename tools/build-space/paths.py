"""Verify Unix output layouts against independent file counters, then the fork CLI."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile


def write(path, size):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(b"X" * size)
    return path.stat().st_blocks * 512


def case(cargo, probe, root, build, target):
    manifest = root / "Cargo.toml"
    manifest.write_text('[workspace]\n[package]\nname="layout"\nversion="1.0.0"\nedition="2024"\n')
    (root / "src").mkdir()
    (root / "src/lib.rs").write_text("")
    env = dict(os.environ, CARGO_HOME=str(root / "home"), CARGO_NET_OFFLINE="true",
               CARGO_TARGET_DIR=str(target), CARGO_BUILD_BUILD_DIR=str(build))

    def run(*args):
        return subprocess.check_output(args, cwd=root, env=env, text=True).rstrip("\n")

    metadata = json.loads(run(cargo, "metadata", "--format-version", "1", "--no-deps",
                              "--offline", "--manifest-path", manifest))
    if (Path(metadata["build_directory"]), Path(metadata["target_directory"])) != (build, target):
        raise RuntimeError("Cargo output roots differ from fixture")

    cache = build / "debug/incremental/crate"
    exclusive = write(cache / "private", 4096)
    shared = write(cache / "shared", 8192)
    other = write(target / "debug/artifact", 2048)
    (target / "debug/link").hardlink_to(cache / "shared")
    (build / "cycle").symlink_to(build)
    total = exclusive + shared + other
    for limit in (0, total, total + 1):
        expected = (
            f"allocated_bytes={total} logical_bytes=14336 "
            f"incremental_bytes={exclusive + shared} incremental_exclusive_bytes={exclusive} "
            f"over_budget_bytes={max(0, total - limit)}"
        )
        if probe:
            actual = run(probe, metadata["build_directory"], metadata["target_directory"], str(limit))
        else:
            actual = run(cargo, "report", "build-space", "--manifest-path", manifest,
                         "--limit-bytes", str(limit))
        if actual != expected:
            raise RuntimeError(f"{build} {target}: expected {expected!r}, got {actual!r}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cargo")
    parser.add_argument("--probe", type=Path, help="module executable instead of fork subcommand")
    args = parser.parse_args()
    for left, right in (("build", "out"), ("out", "out"), ("out/work", "out"), ("out", "out/final")):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            case(args.cargo, args.probe, root, root / left, root / right)
    mode = "metadata + module" if args.probe else "fork CLI"
    print(f"{mode}: 4 layouts x 3 budgets passed")
