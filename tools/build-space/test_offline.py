import gzip
import hashlib
import io
import json
import os
import subprocess
import sys
from pathlib import Path
import tarfile
from tempfile import TemporaryDirectory
import unittest
from unittest import mock

import collect_packs
import offline


class Offline(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.lock = self.root / "Cargo.lock"
        self.out = self.root / "vendor"
        self.archive = self.root / "fixture-1.0.0.crate"
        self.seed()

    def seed(self, extra=None, *, files=()):
        with tarfile.open(self.archive, "w:gz") as bundle:
            data = b'[package]\nname="fixture"\nversion="1.0.0"\n'
            item = tarfile.TarInfo("fixture-1.0.0/Cargo.toml")
            item.size = len(data)
            bundle.addfile(item, io.BytesIO(data))
            source = b"pub const ANSWER: u8 = 42;"
            item = tarfile.TarInfo("fixture-1.0.0/src/lib.rs")
            item.size = len(source)
            bundle.addfile(item, io.BytesIO(source))
            for name, payload in files:
                item = tarfile.TarInfo(f"fixture-1.0.0/{name}")
                item.size = len(payload)
                bundle.addfile(item, io.BytesIO(payload))
            if extra:
                bundle.addfile(extra)
        self.lock.write_text(f"""
version = 4
[[package]]
name = "local"
version = "0.1.0"
[[package]]
name = "fixture"
version = "1.0.0"
source = "{offline.CRATES_IO}"
checksum = "{hashlib.sha256(self.archive.read_bytes()).hexdigest()}"
""")

    def stage(self):
        return offline.prepare(self.lock, [self.root], self.out)

    def test_directory_source(self):
        self.assertEqual(self.stage(), 0)
        package = self.out / "fixture-1.0.0"
        info = json.loads((package / ".cargo-checksum.json").read_bytes())
        self.assertEqual(info["package"], offline.sha256(self.archive))
        self.assertEqual(info["files"], {
            path: offline.sha256(package / path) for path in ("Cargo.toml", "src/lib.rs")
        })
        with self.assertRaises(FileExistsError):
            self.stage()

    def test_member_checksums_without_staged_file_rehashes(self):
        files = {"empty": b"", "src/data.bin": bytes(range(256)) * 1024 + b"tail"}
        self.seed(files=files.items())
        with mock.patch.object(offline, "sha256", wraps=offline.sha256) as hash_file:
            self.assertEqual(self.stage(), 0)
        # Only the original archive is hashed by path during the audit.
        hash_file.assert_called_once_with(self.archive)
        package = self.out / "fixture-1.0.0"
        checksums = json.loads((package / ".cargo-checksum.json").read_bytes())["files"]
        for name, payload in files.items():
            self.assertEqual((package / name).read_bytes(), payload)
            self.assertEqual(checksums[name], hashlib.sha256(payload).hexdigest())

    def test_short_member_write_is_not_published(self):
        original_open = Path.open

        def short_write(path, mode="r", *args, **kwargs):
            file = original_open(path, mode, *args, **kwargs)
            if mode == "xb" and path.name == "lib.rs":
                write = file.write
                file.write = lambda block: write(block[:1])
            return file

        with mock.patch.object(Path, "open", short_write):
            with self.assertRaisesRegex(OSError, "short write"):
                self.stage()
        self.assertFalse(self.out.exists())

    def test_locked_smoke(self):
        before = self.lock.read_text().replace(
            'version = "0.1.0"', 'version = "0.1.0"\ndependencies = ["fixture"]'
        )
        self.lock.write_text(before)
        (self.root / "Cargo.toml").write_text("""
[workspace]
[package]
name = "local"
version = "0.1.0"
edition = "2024"
[dependencies]
fixture = "=1.0.0"
""")
        (self.root / "src").mkdir()
        (self.root / "src/main.rs").write_text("fn main() { assert_eq!(fixture::ANSWER, 42); }")
        self.assertEqual(self.stage(), 0)
        subprocess.run([
            "cargo", "--config", 'source.crates-io.replace-with="archives"',
            "--config", "source.archives.directory=" + json.dumps(str(self.out), ensure_ascii=False),
            "run", "--locked", "--offline", "--release",
        ], check=True, cwd=self.root, env=dict(
            os.environ, CARGO_HOME=str(self.root / "home"),
            CARGO_TARGET_DIR=str(self.root / "target"),
            CARGO_BUILD_BUILD_DIR=str(self.root / "build"),
        ))
        self.assertEqual(self.lock.read_text(), before)

    def pack(self, data=None, duplicate=False):
        path = self.root / "registry-01.tar"
        with tarfile.open(path, "w") as bundle:
            bundle.addfile(tarfile.TarInfo("../ignored.crate"))
            for _ in range(2 if duplicate else 1):
                item = tarfile.TarInfo(self.archive.name)
                payload = self.archive.read_bytes() if data is None else data
                item.size = len(payload)
                bundle.addfile(item, io.BytesIO(payload))
        manifest = self.root / "manifest.json"
        manifest.write_text(json.dumps({"files": {path.name: {
            "bytes": path.stat().st_size, "sha256": offline.sha256(path)
        }}}))
        return manifest, offline.sha256(manifest)

    def test_collect_pack(self):
        manifest, pin = self.pack()
        matches = collect_packs.collect(self.lock, manifest, pin, self.out)
        self.assertEqual(matches, {"fixture-1.0.0": "registry-01.tar"})
        self.assertEqual(list(self.out.iterdir()), [self.out / self.archive.name])
        self.assertEqual((self.out / self.archive.name).read_bytes(), self.archive.read_bytes())
        with self.assertRaises(FileExistsError):
            collect_packs.collect(self.lock, manifest, pin, self.out)

    def test_manifest_and_pack_pins(self):
        manifest, pin = self.pack()
        with self.assertRaisesRegex(ValueError, "wrong manifest"):
            collect_packs.collect(self.lock, manifest, "0" * 64, self.out)
        (self.root / "registry-01.tar").write_bytes(b"other")
        with self.assertRaisesRegex(ValueError, "invalid registry pack"):
            collect_packs.collect(self.lock, manifest, pin, self.out)
        self.assertFalse(self.out.exists())

    def test_wrong_member_or_duplicate(self):
        for params in ({"data": b"other"}, {"duplicate": True}):
            manifest, pin = self.pack(**params)
            with self.assertRaisesRegex(ValueError, "checksum mismatch|duplicate member"):
                collect_packs.collect(self.lock, manifest, pin, self.out)
            self.assertFalse(self.out.exists())

    def runtime_pack(self, names, *, symlink=False, data=None):
        archive = self.root / "registry.tar.gz"
        payload = self.archive.read_bytes() if data is None else data
        with tarfile.open(archive, "w:gz") as bundle:
            for name in names:
                item = tarfile.TarInfo(name + self.archive.name)
                if symlink:
                    item.type = tarfile.SYMTYPE
                    item.linkname = "outside"
                    bundle.addfile(item)
                else:
                    item.size = len(payload)
                    bundle.addfile(item, io.BytesIO(payload))
        return archive

    def run_collector(self, source, *, runtime=True, pin=None, success=True):
        result = subprocess.run([
            sys.executable, "-B", collect_packs.__file__, "--lock", self.lock,
            *(["--runtime-archive"] if runtime else []),
            source, pin or offline.sha256(source), self.out,
        ], capture_output=True, text=True)
        self.assertEqual(result.returncode, 0 if success else 2, result.stderr)
        if success:
            self.assertEqual((self.out / self.archive.name).read_bytes(), self.archive.read_bytes())
        else:
            self.assertFalse(self.out.exists())
            self.assertEqual(result.stdout, "")
        return result

    def test_numbered_pack_cli_stays_compatible(self):
        manifest, pin = self.pack()
        result = self.run_collector(manifest, runtime=False, pin=pin)
        self.assertEqual(result.stdout, f"registry-01.tar\t{self.archive.name}\n")

    def test_runtime_only_accepts_direct_members(self):
        ignored = ["", "/registry/", "././registry/", "registry//", "registry/./",
                   "registry/../", "./registry/index/", "other/registry/"]
        self.run_collector(self.runtime_pack(ignored), success=False)
        for prefix in ("registry/", "./registry/"):
            source = self.runtime_pack(ignored + [prefix])
            result = self.run_collector(source)
            self.assertEqual(result.stdout, f"{source.name}\t{self.archive.name}\n")
            self.assertEqual(list(self.out.iterdir()), [self.out / self.archive.name])
            (self.out / self.archive.name).unlink()
            self.out.rmdir()

    def test_runtime_rejects_duplicate_or_invalid_payload(self):
        for kwargs in [
            dict(names=["registry/", "./registry/"]),
            dict(names=["registry/"], symlink=True),
            dict(names=["registry/"], data=b"wrong crate"),
        ]:
            with self.subTest(kwargs=kwargs):
                self.run_collector(self.runtime_pack(**kwargs), success=False)

    def test_runtime_pin_and_gzip_trailer(self):
        source = self.runtime_pack(["registry/"])
        self.run_collector(source, pin="0" * 64, success=False)
        # Even a matching pin must not publish a payload from a truncated stream.
        source.write_bytes(source.read_bytes()[:-4])
        self.run_collector(source, success=False)

    def test_runtime_corrupt_tar_after_matching_member(self):
        source = self.runtime_pack(["registry/"])
        with tarfile.open(source, "r:gz") as bundle:
            bundle.getmembers()
            end = bundle.offset
        prefix = gzip.decompress(source.read_bytes())[:end]
        for suffix in (b"", b"x" * 512 + bytes(1024), bytes(1024) + b"x"):
            source.write_bytes(gzip.compress(prefix + suffix))
            self.run_collector(source, success=False)

    def test_missing(self):
        self.archive.unlink()
        self.assertEqual(self.stage(), 1)
        self.assertFalse(self.out.exists())

    def test_corrupt(self):
        self.archive.write_bytes(b"changed")
        with self.assertRaises(ValueError):
            self.stage()
        self.assertFalse(self.out.exists())

    def test_unsupported_source(self):
        self.lock.write_text(self.lock.read_text().replace(offline.CRATES_IO, "registry+other"))
        with self.assertRaises(ValueError):
            self.stage()

    def test_parent_and_symlink(self):
        link = tarfile.TarInfo("fixture-1.0.0/link")
        link.type = tarfile.SYMTYPE
        for item in (tarfile.TarInfo("fixture-1.0.0/../bad"), link):
            self.seed(item)
            with self.assertRaises(ValueError):
                self.stage()
            self.assertFalse(self.out.exists())


if __name__ == "__main__":
    unittest.main()
