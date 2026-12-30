//! Read-only accounting for a quiescent pair of Cargo output trees on Unix.
//! Counts regular files only. Block counts cannot distinguish shared extents
//! (e.g. reflinks) and do not predict space freed on a particular filesystem.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

type FileId = (u64, u64);

struct Usage {
    blocks: u64,
    logical: u64,
    links: u64,
    incremental_links: u64,
}

#[derive(Default)]
struct Inventory {
    directories: HashSet<FileId>,
    files: HashMap<FileId, Usage>,
}

impl Inventory {
    fn scan(&mut self, root: &Path, build: bool) -> io::Result<()> {
        // Strip trailing separators before lstat, even for "link/".
        let root = root.components().as_path();
        let metadata = match fs::symlink_metadata(root) {
            Ok(metadata) => metadata,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        if !metadata.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("expected a non-symlink directory at {}", root.display()),
            ));
        }
        // Retain just the directory identity while waiting to visit its children.
        let root_id = (metadata.dev(), metadata.ino());
        let mut pending = vec![(root.to_owned(), root_id, false)];
        while let Some((dir, id, incremental)) = pending.pop() {
            if !self.directories.insert(id) {
                continue;
            }
            for entry in fs::read_dir(&dir)? {
                let entry = entry?;
                let meta = entry.metadata()?; // DirEntry::metadata does not follow symlinks.
                if meta.is_dir() {
                    let path = entry.path();
                    let in_cache = incremental || (build && is_incremental_root(root, &path));
                    pending.push((path, (meta.dev(), meta.ino()), in_cache));
                } else if meta.is_file() {
                    let usage = self
                        .files
                        .entry((meta.dev(), meta.ino()))
                        .or_insert_with(|| Usage {
                            blocks: meta.blocks(),
                            logical: meta.len(),
                            links: meta.nlink(),
                            incremental_links: 0,
                        });
                    if incremental {
                        usage.incremental_links += 1;
                    }
                }
            }
        }
        Ok(())
    }
}

// <build>/[<target>/]<profile>/incremental. In particular, a package
// named "incremental" under <profile>/build is not a rustc cache.
fn is_incremental_root(root: &Path, path: &Path) -> bool {
    if path.file_name() != Some("incremental".as_ref()) {
        return false;
    }
    let Ok(relative) = path.strip_prefix(root) else {
        return false;
    };
    match relative.components().count() {
        2 => true,
        3 => relative.parent().and_then(Path::file_name) != Some("build".as_ref()),
        _ => false,
    }
}

pub(super) fn render(build: &Path, target: &Path, limit: Option<u64>) -> io::Result<String> {
    let mut inventory = Inventory::default();
    // Scan build first so overlapping roots retain their cache classification.
    inventory.scan(build, true)?;
    inventory.scan(target, false)?;

    let (mut allocated, mut logical, mut incremental, mut exclusive) =
        (0_u128, 0_u128, 0_u128, 0_u128);
    for file in inventory.files.values() {
        // Keep the native block count per inode and widen before converting to bytes.
        let bytes = u128::from(file.blocks) * 512;
        allocated += bytes;
        logical += u128::from(file.logical);
        if file.incremental_links > 0 {
            incremental += bytes;
            // This excludes hard links beyond either root as well.
            if file.incremental_links == file.links {
                exclusive += bytes;
            }
        }
    }
    let mut report = format!(
        "allocated_bytes={allocated} logical_bytes={logical} \
         incremental_bytes={incremental} incremental_exclusive_bytes={exclusive}"
    );
    if let Some(limit) = limit {
        let over = allocated.saturating_sub(u128::from(limit));
        report.push_str(&format!(" over_budget_bytes={over}"));
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn fixture(test: impl FnOnce(&Path) -> io::Result<()>) -> io::Result<()> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "build-space-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        fs::create_dir(&dir)?;
        let result = test(&dir);
        fs::remove_dir_all(dir)?;
        result
    }

    fn sample(path: &Path) -> io::Result<u64> {
        fs::write(path, [7_u8; 4096])?;
        Ok(fs::metadata(path)?.blocks() * 512)
    }

    #[test]
    fn missing_roots_stay_absent() -> io::Result<()> {
        fixture(|dir| {
            let root = dir.join("missing");
            assert_eq!(
                render(&root, &root, Some(1))?,
                "allocated_bytes=0 logical_bytes=0 incremental_bytes=0 incremental_exclusive_bytes=0 over_budget_bytes=0"
            );
            assert!(!root.exists());
            Ok(())
        })
    }

    #[test]
    fn overlapping_roots_count_each_link_once() -> io::Result<()> {
        fixture(|dir| {
            let build = dir.join("work");
            let cache = build.join("triple/debug/incremental");
            fs::create_dir_all(&cache)?;
            let bytes = sample(&cache.join("a"))?;
            fs::hard_link(cache.join("a"), cache.join("b"))?;
            for target in [dir, &build, &cache] {
                assert_eq!(
                    render(&build, target, Some(0))?,
                    format!(
                        "allocated_bytes={bytes} logical_bytes=4096 incremental_bytes={bytes} incremental_exclusive_bytes={bytes} over_budget_bytes={bytes}"
                    )
                );
            }
            Ok(())
        })
    }

    #[test]
    fn wide_cache_preserves_sparse_lengths_and_block_counts() -> io::Result<()> {
        fixture(|dir| {
            let cache = dir.join("debug/incremental");
            let mut bytes = 0;
            for index in 0..32 {
                let child = cache.join(index.to_string());
                fs::create_dir_all(&child)?;
                let path = child.join("data");
                let file = fs::File::create(&path)?;
                file.set_len(1024 * 1024)?;
                bytes += file.metadata()?.blocks() * 512;
            }
            assert_eq!(
                render(dir, &cache, Some(bytes))?,
                format!(
                    "allocated_bytes={bytes} logical_bytes=33554432 incremental_bytes={bytes} incremental_exclusive_bytes={bytes} over_budget_bytes=0"
                )
            );
            Ok(())
        })
    }

    #[test]
    fn external_links_and_separate_target_are_not_exclusive() -> io::Result<()> {
        fixture(|dir| {
            let build = dir.join("work");
            let cache = build.join("debug/incremental/unit/session");
            let target = dir.join("out");
            let other = target.join("debug/incremental");
            let package = build.join("debug/build/incremental");
            for path in [&cache, &other, &package] {
                fs::create_dir_all(path)?;
            }
            let inc = sample(&cache.join("a"))? + sample(&cache.join("b"))?;
            fs::hard_link(cache.join("a"), dir.join("outside"))?;
            fs::hard_link(cache.join("b"), target.join("linked"))?;
            let total = inc + sample(&other.join("c"))? + sample(&package.join("d"))?;
            assert_eq!(
                render(&build, &target, None)?,
                format!(
                    "allocated_bytes={total} logical_bytes=16384 incremental_bytes={inc} incremental_exclusive_bytes=0"
                )
            );
            Ok(())
        })
    }

    #[test]
    fn skip_descendant_symlinks_and_reject_symlink_roots() -> io::Result<()> {
        fixture(|dir| {
            let root = dir.join("work");
            fs::create_dir(&root)?;
            sample(&dir.join("outside"))?;
            symlink(dir, root.join("cycle"))?;
            symlink(dir.join("outside"), root.join("link"))?;
            assert_eq!(
                render(&root, &root, None)?,
                "allocated_bytes=0 logical_bytes=0 incremental_bytes=0 incremental_exclusive_bytes=0"
            );
            for link in ["cycle", "cycle/", "cycle/."] {
                assert_eq!(
                    render(&root, &root.join(link), None).unwrap_err().kind(),
                    io::ErrorKind::InvalidInput
                );
            }
            Ok(())
        })
    }
}
