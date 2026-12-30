"""Collect lock-matched .crate files from pinned, local registry tar packs."""

import argparse
import hashlib
import json
from pathlib import Path
import re
import shutil
import tarfile
import tempfile

import offline


def collect(lock, manifest, digest, out):
    required = offline.required(lock)
    data = manifest.read_bytes()
    if hashlib.sha256(data).hexdigest() != digest:
        raise ValueError("wrong manifest SHA-256")
    packs = {name: info for name, info in json.loads(data)["files"].items()
             if re.fullmatch(r"registry-[0-9]+\.tar", name)}
    if not packs:
        raise ValueError("expected numbered registry packs")
    if out.exists() or out.is_symlink():
        raise FileExistsError(out)

    with tempfile.TemporaryDirectory(dir=out.parent) as temp:
        directory = Path(temp) / "matched"
        directory.mkdir()
        matched = {}
        for name, info in sorted(packs.items()):
            path = manifest.parent / name
            if (path.is_symlink() or not path.is_file()
                    or path.stat().st_size != info["bytes"]
                    or offline.sha256(path) != info["sha256"]):
                raise ValueError(f"invalid registry pack: {name}")
            with tarfile.open(path, "r:") as bundle:
                for entry in bundle:
                    # Never resolve a tar path. Accept only exact, flat lock names.
                    stem = entry.name.removesuffix(".crate")
                    if not entry.name.endswith(".crate") or stem not in required:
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
    parser.add_argument("manifest", type=Path)
    parser.add_argument("manifest_sha256")
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    try:
        matches = collect(args.lock, args.manifest, args.manifest_sha256, args.output)
    except (OSError, ValueError, KeyError, TypeError, tarfile.TarError) as error:
        parser.error(str(error))
    for stem, pack in sorted(matches.items()):
        print(f"{pack}\t{stem}.crate")
