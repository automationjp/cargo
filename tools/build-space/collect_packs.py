"""Collect lock-matched .crate files from pinned, local registry tar packs."""

import argparse
import gzip
import hashlib
import io
import json
from pathlib import Path
import re
import shutil
import tarfile
import tempfile
import zlib

import offline


def bundles(manifest, digest, runtime_archive):
    if runtime_archive:
        if manifest.is_symlink() or not manifest.is_file():
            raise ValueError("expected a regular runtime archive")
        with manifest.open("rb") as raw:
            if hashlib.file_digest(raw, "sha256").hexdigest() != digest:
                raise ValueError("wrong runtime archive SHA-256")
            raw.seek(0)
            with io.BufferedReader(gzip.GzipFile(fileobj=raw, mode="rb")) as stream:
                with tarfile.open(fileobj=stream, mode="r:") as bundle:
                    yield manifest.name, bundle
                    # tarfile may treat an invalid later header as end of input.
                    # Require the two zero blocks and verify the gzip trailer too.
                    stream.seek(bundle.offset)
                    if stream.read(1024) != bytes(1024):
                        raise ValueError("invalid runtime tar terminator")
                while block := stream.read(128 * 1024):
                    if any(block):
                        raise ValueError("unexpected data after runtime tar")
        return

    data = manifest.read_bytes()
    if hashlib.sha256(data).hexdigest() != digest:
        raise ValueError("wrong manifest SHA-256")
    packs = {name: info for name, info in json.loads(data)["files"].items()
             if re.fullmatch(r"registry-[0-9]+\.tar", name)}
    if not packs:
        raise ValueError("expected numbered registry packs")
    for name, info in sorted(packs.items()):
        path = manifest.parent / name
        if (path.is_symlink() or not path.is_file()
                or path.stat().st_size != info["bytes"]
                or offline.sha256(path) != info["sha256"]):
            raise ValueError(f"invalid registry pack: {name}")
        with tarfile.open(path, "r:") as bundle:
            yield name, bundle


def collect(lock, manifest, digest, out, *, runtime_archive=False):
    required = offline.required(lock)
    if out.exists() or out.is_symlink():
        raise FileExistsError(out)

    with tempfile.TemporaryDirectory(dir=out.parent) as temp:
        directory = Path(temp) / "matched"
        directory.mkdir()
        matched = {}
        for name, bundle in bundles(manifest, digest, runtime_archive):
            for entry in bundle:
                # Strip only the two literal prefixes. Never resolve or normalize a tar path.
                filename = entry.name
                if runtime_archive:
                    filename = filename.removeprefix("./")
                    if not filename.startswith("registry/"):
                        continue
                    filename = filename.removeprefix("registry/")
                stem = filename.removesuffix(".crate")
                if not filename.endswith(".crate") or stem not in required:
                    continue
                if not entry.isfile() or stem in matched:
                    raise ValueError(f"invalid or duplicate member: {entry.name}")
                archive = directory / f"{stem}.crate"
                with bundle.extractfile(entry) as source, archive.open("xb") as target:
                    shutil.copyfileobj(source, target)
                if offline.sha256(archive) != required[stem]:
                    raise ValueError(f"lock checksum mismatch: {entry.name}")
                matched[stem] = name
        if not matched:
            raise ValueError("no locked archives found")
        directory.rename(out)
    return matched


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--lock", type=Path, default=Path("Cargo.lock"))
    parser.add_argument("--runtime-archive", action="store_true",
                        help="read a pinned Rust-Runtime registry tar.gz instead of a manifest")
    parser.add_argument("source", type=Path)
    parser.add_argument("sha256")
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    try:
        matches = collect(args.lock, args.source, args.sha256, args.output,
                          runtime_archive=args.runtime_archive)
    except (OSError, EOFError, ValueError, KeyError, TypeError, tarfile.TarError, zlib.error) as error:
        parser.error(str(error))
    for stem, pack in sorted(matches.items()):
        print(f"{pack}\t{stem}.crate")
