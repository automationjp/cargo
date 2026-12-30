# Offline checks for the Unix build-space experiment

Run from this fork's root with the [Rust-Runtime 1.101.0 export](https://github.com/automationjp/Rust-Runtime/blob/main/docs/official-toolchain.md)
ahead of other toolchains on PATH. Use a clean Linux environment without
compiler or Cargo config overrides. Work paths must be fresh and absolute.

```sh
# The Cargo binary disables its unit harness. Test the actual module directly.
sh tools/build-space/check.sh /scratch/cargo-module

# Inventory only. Each input is a flat directory of original .crate archives.
python3 tools/build-space/offline.py /runtime/packs/registry/crates.io /other/cache >missing.sha256

# In a complete checkout with all inputs, also build the fork and test the CLI.
sh tools/build-space/check.sh /scratch/cargo-cli /runtime/packs/registry/crates.io /other/cache
```

The checks use Python 3.12+ standard libraries. The module run also obtains
paths from the installed Cargo metadata command and compares the actual
accounting module with file sizes and block counts for four directory layouts
and three budgets. The full run repeats the same expectations with the
newly built report subcommand instead of the direct module probe.

For every crates.io identity across all targets in Cargo.lock it checks the first supplied archive
of that name against the exact SHA-256. Missing items are emitted in
sha256sum format (exit 1). Invalid inputs abort the run (exit 2); discard
partial output. No version substitutions, dependency downloads, or writes to
existing stores. The inventory does not validate the local workspace members.

In full mode, check.sh also runs staging tests with an independent offline
Rust fixture. If all archives are present it constructs a Cargo directory
source with per-file checksums, running both the release build and the exact
CLI test with --locked --offline. Use trusted, idle inputs, an exclusive
workspace, installed native build prerequisites and network isolation.
Cargo offline mode does not sandbox package build scripts. The work directory
retains missing.sha256, compiled artifacts and any CLI log for inspection.
A successful module or staging check alone does not verify the Cargo binary.


## Reusing local registry tar packs

If a trusted offline bundle supplies numbered registry tar files next to
its manifest, import the matching archives into a separate, new directory.
Pin the manifest SHA-256 independently using the approved bundle revision.

```sh
python3 -B tools/build-space/collect_packs.py \
    /bundle/manifest.json "$MANIFEST_SHA256" /scratch/imported >matched.tsv
python3 -B tools/build-space/offline.py /scratch/imported /other/cache >missing.sha256
```

The manifest's `files` map must contain `registry-NN.tar` keys with integer
`bytes` and lowercase `sha256` fields. The collector checks all numbered
packs, copies only regular files with names exactly matching flat, locked
`.crate` filenames, and verifies each payload against Cargo.lock. It never
extracts the tree or runs package code. A duplicate matching member, wrong
checksum, or missing pack aborts publication. Successful import can be a
partial set. Use the inventory command to identify remaining gaps before
the full check. Keep the original bundles and notices with their sources.

## Importing a Rust-Runtime registry archive

Use the SHA-256 of the complete compressed archive from the approved release
record. Supply a new output path. The numbered pack command above is unchanged.

```sh
python3 -B tools/build-space/collect_packs.py --runtime-archive \
    /bundle/Rust-Runtime-registry-20261228.tar.gz "$ARCHIVE_SHA256" \
    /scratch/runtime-import >runtime-matches.tsv
python3 -B tools/build-space/offline.py \
    /other/cache /scratch/runtime-import >missing.sha256
```

Only exact `registry/<name>-<version>.crate` and `./registry/<name>-<version>.crate`
members from Cargo.lock are considered. The collector ignores nested paths and
the registry index. It verifies the outer SHA-256 and each selected payload.
A duplicate across the two prefixes, a matching link, a checksum mismatch, or
a damaged gzip stream prevents publication. The match list can overlap an
existing cache. Use the combined inventory to count distinct locked packages.
