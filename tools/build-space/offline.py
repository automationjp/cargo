"""Inventory Cargo.lock archives or assemble a fresh directory source (Python 3.12+)."""

import argparse
import hashlib
import io
import json
from pathlib import Path, PurePosixPath
import re
import sys
import tarfile
import tempfile
import tomllib


CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"


def sha256(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def required(lock):
    packages = {}
    with lock.open("rb") as file:
        records = tomllib.load(file)["package"]
    for record in records:
        if "source" not in record:
            continue
        name, version, digest = record["name"], record["version"], record["checksum"]
        if (record["source"] != CRATES_IO
                or not re.fullmatch(r"[a-zA-Z0-9_-]+", name)
                or not re.fullmatch(r"[0-9][a-zA-Z0-9.+-]*", version)
                or not re.fullmatch(r"[a-f0-9]{64}", digest)):
            raise ValueError(f"unsupported lock entry: {name} {version}")
        stem = f"{name}-{version}"
        if stem in packages:
            raise ValueError(f"duplicate entry: {stem}")
        packages[stem] = digest
    if not packages:
        raise ValueError("expected registry dependencies")
    return packages


def audit(packages, roots):
    ready = {}
    for root in roots:
        if not root.is_dir():
            raise ValueError(f"archive directory missing: {root}")
    for stem, digest in sorted(packages.items()):
        for root in roots:
            archive = root / f"{stem}.crate"
            if archive.is_symlink():
                raise ValueError(f"archive symlink: {archive}")
            if archive.exists():
                if not archive.is_file() or sha256(archive) != digest:
                    raise ValueError(f"invalid archive: {archive}")
                ready[stem] = archive
                break
        else:
            print(f"{digest}  {stem}.crate")
    return ready


def unpack(archive, stem, digest, directory):
    # Recheck the exact buffer we unpack. Never extract links or other special files.
    data = archive.read_bytes()
    if hashlib.sha256(data).hexdigest() != digest:
        raise ValueError(f"archive changed: {archive}")
    package = directory / stem
    package.mkdir()
    checksums = {}
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as bundle:
        for item in bundle:
            path = PurePosixPath(item.name)
            if (path.parts[:1] != (stem,) or ".." in path.parts
                    or not (item.isfile() or item.isdir())):
                raise ValueError(f"unexpected archive entry: {item.name}")
            if item.isdir():
                continue
            destination = directory / path
            destination.parent.mkdir(parents=True, exist_ok=True)
            # Record the bytes from the verified archive as they are staged.
            member_hash = hashlib.sha256()
            with destination.open("xb") as output, bundle.extractfile(item) as source:
                while block := source.read(128 * 1024):
                    if output.write(block) != len(block):
                        raise OSError(f"short write to {destination}")
                    member_hash.update(block)
            if item.mode & 0o111:
                destination.chmod(0o755)
            checksums[path.relative_to(stem).as_posix()] = member_hash.hexdigest()
    with (package / "Cargo.toml").open("rb") as file:
        identity = tomllib.load(file)["package"]
    if f"{identity['name']}-{identity['version']}" != stem:
        raise ValueError(f"package identity mismatch: {stem}")
    with (package / ".cargo-checksum.json").open("x") as file:
        json.dump({"files": checksums, "package": digest}, file, sort_keys=True)


def prepare(lock, roots, destination=None):
    packages = required(lock)
    ready = audit(packages, roots)
    print(f"verified={len(ready)} required={len(packages)} "
          f"missing={len(packages)-len(ready)}", file=sys.stderr)
    if len(ready) != len(packages):
        return 1
    if destination is not None:
        if destination.exists() or destination.is_symlink():
            raise FileExistsError(destination)
        with tempfile.TemporaryDirectory(dir=destination.parent) as temp:
            directory = Path(temp) / "vendor"
            directory.mkdir()
            for stem, archive in ready.items():
                unpack(archive, stem, packages[stem], directory)
            directory.rename(destination)
    return 0


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--lock", type=Path, default=Path("Cargo.lock"))
    parser.add_argument("--stage", type=Path, help="absent output directory")
    parser.add_argument("archives", nargs="+", type=Path)
    args = parser.parse_args()
    try:
        sys.exit(prepare(args.lock, args.archives, args.stage))
    except (KeyError, TypeError, ValueError, OSError, tarfile.TarError) as error:
        parser.error(str(error))
