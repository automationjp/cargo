import hashlib
import io
import json
import os
import subprocess
from pathlib import Path
import tarfile
from tempfile import TemporaryDirectory
import unittest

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

    def seed(self, extra=None):
        with tarfile.open(self.archive, "w:gz") as bundle:
            data = b'[package]\nname="fixture"\nversion="1.0.0"\n'
            item = tarfile.TarInfo("fixture-1.0.0/Cargo.toml")
            item.size = len(data)
            bundle.addfile(item, io.BytesIO(data))
            source = b"pub const ANSWER: u8 = 42;"
            item = tarfile.TarInfo("fixture-1.0.0/src/lib.rs")
            item.size = len(source)
            bundle.addfile(item, io.BytesIO(source))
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
