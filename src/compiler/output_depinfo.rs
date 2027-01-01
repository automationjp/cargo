//! dep-info files for external build system integration.
//! See [`output_depinfo`] for more.

use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};

use cargo_util::collections::HashSet;
use cargo_util::paths;
use cargo_util::paths::normalize_path;
use tracing::debug;

use super::build_runner::OutputFile;
use super::{BuildRunner, FileFlavor, Unit, fingerprint};
use crate::util::{CargoResult, internal};

/// Basically just normalizes a given path and converts it to a string.
fn render_filename<P: AsRef<Path>>(path: P, basedir: Option<&Path>) -> CargoResult<String> {
    fn wrap_path(path: &Path) -> CargoResult<String> {
        path.to_str()
            .ok_or_else(|| internal(format!("path `{:?}` not utf-8", path)))
            .map(|f| f.replace(" ", "\\ "))
    }

    let path = path.as_ref();
    if let Some(basedir) = basedir {
        let norm_path = normalize_path(path);
        match norm_path.strip_prefix(basedir) {
            Ok(relpath) => wrap_path(relpath),
            _ => wrap_path(path),
        }
    } else {
        wrap_path(path)
    }
}

/// Collects all dependencies of the `unit` for the output dep info file.
///
/// Dependencies will be stored in `deps`, including:
///
/// * dependencies from [fingerprint dep-info]
/// * paths from `rerun-if-changed` build script instruction
/// * ...and traverse transitive dependencies recursively
///
/// [fingerprint dep-info]: super::fingerprint#fingerprint-dep-info-files
fn add_deps_for_unit<'unit, 'graph: 'unit>(
    deps: &mut BTreeSet<PathBuf>,
    build_runner: &mut BuildRunner<'graph, '_>,
    unit: &'unit Unit,
    visited: &mut HashSet<&'unit Unit>,
) -> CargoResult<()> {
    // The graph outlives this traversal. Hash the interned units by reference
    // so shared dependencies do not need another handle on each incoming edge.
    if !visited.insert(unit) {
        return Ok(());
    }

    // units representing the execution of a build script don't actually
    // generate a dep info file, so we just keep on going below
    if !unit.mode.is_run_custom_build() {
        // Add dependencies from rustc dep-info output (stored in fingerprint directory)
        let dep_info_loc = fingerprint::dep_info_loc(build_runner, unit);
        if let Some(paths) = fingerprint::parse_dep_info(
            unit.pkg.root(),
            build_runner.files().host_build_root(),
            build_runner.bcx.ws.root(),
            &dep_info_loc,
        )? {
            for path in paths.files.into_keys() {
                deps.insert(path);
            }
        } else {
            debug!(
                "can't find dep_info for {:?} {}",
                unit.pkg.package_id(),
                unit.target
            );
            return Err(internal("dep_info missing"));
        }
    }

    // Add rerun-if-changed dependencies
    if let Some(metadata_vec) = build_runner.find_build_script_metadatas(unit) {
        for metadata in metadata_vec {
            if let Some(output) = build_runner
                .build_script_outputs
                .lock()
                .unwrap()
                .get(metadata)
            {
                for path in &output.rerun_if_changed {
                    let package_root = unit.pkg.root();

                    let path = if path.as_os_str().is_empty() {
                        // Joining with an empty path causes Rust to add a trailing path separator.
                        // On Windows, this would add an invalid trailing backslash to the .d file.
                        package_root.to_path_buf()
                    } else {
                        // The paths we have saved from the unit are of arbitrary relativeness and
                        // may be relative to the crate root of the dependency.
                        package_root.join(path)
                    };

                    deps.insert(path);
                }
            }
        }
    }

    // Recursively traverse all transitive dependencies
    for dep in build_runner.unit_deps(unit) {
        if dep.unit.is_local() {
            add_deps_for_unit(deps, build_runner, &dep.unit, visited)?;
        }
    }
    Ok(())
}

fn dep_info_targets(outputs: &[OutputFile]) -> impl Iterator<Item = &Path> {
    outputs.iter().filter_map(|output| match output.flavor {
        FileFlavor::DebugInfo | FileFlavor::Auxiliary | FileFlavor::Sbom | FileFlavor::Unremap => {
            None
        }
        _ => output.hardlink.as_deref(),
    })
}

/// Save a `.d` dep-info file for the given unit. This is the third kind of
/// dep-info mentioned in [`fingerprint`] module.
///
/// Argument `unit` is expected to be the root unit, which will be uplifted.
///
/// Cargo emits its own dep-info files in the output directory. This is
/// only done for every "uplifted" artifact. These are intended to be used
/// with external build systems so that they can detect if Cargo needs to be
/// re-executed.
///
/// It includes all the entries from the `rustc` dep-info file, and extends it
/// with any `rerun-if-changed` entries from build scripts. It also includes
/// sources from any path dependencies. Registry dependencies are not included
/// under the assumption that changes to them can be detected via changes to
/// `Cargo.lock`.
///
/// [`fingerprint`]: super::fingerprint#dep-info-files
pub fn output_depinfo(build_runner: &mut BuildRunner<'_, '_>, unit: &Unit) -> CargoResult<()> {
    let bcx = build_runner.bcx;
    // Every dependency and output uses the same base. Check the original
    // path before normalization, including any components removed by `..`.
    let basedir = match &bcx.gctx.build_config()?.dep_info_basedir {
        Some(value) => {
            let path = value.resolve(bcx.gctx.cwd());
            path.to_str()
                .ok_or_else(|| anyhow::format_err!("build.dep-info-basedir path not utf-8"))?;
            Some(normalize_path(&path))
        }
        None => None,
    };
    let basedir = basedir.as_deref();
    // Tests, checks and intermediate rlibs often have no uplifted output.
    // Avoid traversing the local dependency graph and reading its fingerprints
    // when there is no external dep-info file to write or remove.
    let outputs = build_runner.outputs(unit)?;
    let mut targets = dep_info_targets(&outputs).peekable();
    if targets.peek().is_none() {
        return Ok(());
    }

    let mut deps = BTreeSet::new();
    let mut visited = HashSet::default();
    let success = add_deps_for_unit(&mut deps, build_runner, unit, &mut visited).is_ok();
    // Render the common part of the rule once, including make's space escapes.
    let mut prerequisites = String::from(":");
    for dep in deps {
        prerequisites.push(' ');
        prerequisites.push_str(&render_filename(dep, basedir)?);
    }
    prerequisites.push('\n');

    for link_dst in targets {
        let output_path = link_dst.with_extension("d");
        if success {
            let target_fn = render_filename(link_dst, basedir)?;

            // Compare exactly what Cargo writes. Parsing as rustc dep-info would
            // unescape spaces and discard the target on the left of the colon.
            if paths::read_bytes(&output_path).is_ok_and(|old| {
                old.strip_prefix(target_fn.as_bytes()) == Some(prerequisites.as_bytes())
            }) {
                continue;
            }
            let mut outfile = paths::create(output_path)?;
            outfile.write_all(target_fn.as_bytes())?;
            outfile.write_all(prerequisites.as_bytes())?;

        // dep-info generation failed, so delete output file. This will
        // usually cause the build system to always rerun the build
        // rule, which is correct if inefficient.
        } else if output_path.exists() {
            paths::remove_file(output_path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_uplifted_primary_outputs_need_dependencies() {
        let file = |flavor, link: Option<&str>| OutputFile {
            path: "raw".into(),
            hardlink: link.map(PathBuf::from),
            export_path: Some("exported".into()),
            flavor,
        };
        let mut outputs = vec![
            file(FileFlavor::Normal, None),
            file(FileFlavor::Linkable, None),
            file(FileFlavor::DebugInfo, Some("debug")),
            file(FileFlavor::Auxiliary, Some("aux")),
            file(FileFlavor::Sbom, Some("sbom")),
            file(FileFlavor::Unremap, Some("unremap")),
        ];
        assert!(dep_info_targets(&outputs).next().is_none());
        outputs.push(file(FileFlavor::Linkable, Some("lib")));
        outputs.push(file(FileFlavor::Normal, Some("bin")));
        assert!(dep_info_targets(&outputs).eq([Path::new("lib"), Path::new("bin")]));
    }
}
