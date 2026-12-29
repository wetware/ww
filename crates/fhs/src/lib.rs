//! Shared inventory policy for the release descriptor and package staging.
//! All paths passed here are relative to the FHS root.

use std::collections::BTreeMap;

use anyhow::{bail, ensure, Result};

pub const KERNEL_PATH: &str = "boot/kernel.wasm";
pub const AUTH_PATH: &str = "boot/auth.wasm";
pub const DISCOVERY_PATH: &str = "boot/discovery.wasm";
pub const STATUS_PATH: &str = "bin/status.wasm";
pub const MAX_FILES: usize = 128;
pub const MAX_FILE_SIZE: u64 = 256 << 20;
pub const MAX_TOTAL_SIZE: u64 = 1 << 30;

/// Validate raw paths before joining, normalizing or collecting into a map.
///
/// Paths keep their exact case; mixed-case source names share one portable
/// namespace. Reject names that collide when ASCII case is folded so a
/// case-sensitive and a case-insensitive installation resolve the same files.
pub fn validate_paths(paths: &[&str]) -> Result<()> {
    ensure!(paths.len() <= MAX_FILES, "too many FHS files");
    ensure!(
        paths.windows(2).all(|pair| pair[0] < pair[1]),
        "duplicate or unsorted FHS paths"
    );
    for &path in paths {
        ensure!(
            path.len() <= 255 - "fhs/".len()
                && path.split('/').count() <= 60
                && path.split('/').all(|part| {
                    part.starts_with(|c: char| c.is_ascii_alphanumeric())
                        && !part.ends_with('.')
                        && part
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
                }),
            "unsafe FHS path: {path:?}"
        );
        for (i, _) in path.match_indices('/') {
            ensure!(
                paths.binary_search(&&path[..i]).is_err(),
                "FHS file used as directory: {path}"
            );
        }
    }
    validate_case_collisions(paths)?;
    for required in [KERNEL_PATH, STATUS_PATH] {
        ensure!(
            paths.contains(&required),
            "missing required FHS file: {required}"
        );
    }
    Ok(())
}

fn validate_case_collisions(paths: &[&str]) -> Result<()> {
    let mut entries: BTreeMap<String, (&str, bool)> = BTreeMap::new();
    for &path in paths {
        for (i, _) in path.match_indices('/') {
            let directory = &path[..i];
            let key = directory.to_ascii_lowercase();
            match entries.get(&key) {
                Some((previous, false)) if *previous == directory => {}
                Some((previous, _)) => {
                    bail!("case-colliding FHS path: {directory:?} conflicts with {previous:?}");
                }
                None => {
                    entries.insert(key, (directory, false));
                }
            }
        }
        let key = path.to_ascii_lowercase();
        if let Some((previous, _)) = entries.get(&key) {
            bail!("case-colliding FHS path: {path:?} conflicts with {previous:?}");
        }
        entries.insert(key, (path, true));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_paths_are_portable_and_disjoint() {
        let valid = [
            STATUS_PATH,
            AUTH_PATH,
            DISCOVERY_PATH,
            KERNEL_PATH,
            "etc/nested/config-1.txt",
            "lib/glia/stdlib/Map.glia",
        ];
        validate_paths(&valid).unwrap();
        assert!(validate_paths(&[STATUS_PATH]).is_err());
        assert!(validate_paths(&[KERNEL_PATH]).is_err());
        assert!(validate_paths(&[KERNEL_PATH, STATUS_PATH]).is_err());
        for path in [
            "",
            "/abs",
            "bin/",
            "bin//a",
            "bin/../foo",
            "bin/./a",
            "bin/.hidden",
            "bin/a.",
            "bin/a b",
            "bin/a\\b",
            "bin/a\0",
            "é",
            KERNEL_PATH,
            &"a".repeat(252),
            &("a/".repeat(60) + "a"),
        ] {
            let mut paths = [STATUS_PATH, KERNEL_PATH, path];
            paths.sort();
            assert!(validate_paths(&paths).is_err(), "{path:?}");
        }
        assert!(validate_paths(&[STATUS_PATH, KERNEL_PATH, "etc", "etc-a", "etc/a"]).is_err());
    }

    #[test]
    fn mixed_case_paths_reject_case_insensitive_collisions() {
        for (first, second) in [
            ("lib/glia/stdlib/Map.glia", "lib/glia/stdlib/map.glia"),
            ("lib/Glia", "lib/glia/Map.glia"),
            ("lib/A/one.glia", "lib/a/two.glia"),
        ] {
            let mut paths = vec![STATUS_PATH, KERNEL_PATH, first, second];
            paths.sort_unstable();
            let error = validate_paths(&paths).unwrap_err().to_string();
            assert!(error.contains("case-colliding FHS path"), "{error}");
        }
        let mut distinct = vec![
            STATUS_PATH,
            KERNEL_PATH,
            "lib/glia/stdlib/Map.glia",
            "lib/glia/stdlib/Option.glia",
        ];
        distinct.sort_unstable();
        validate_paths(&distinct).unwrap();
    }
}
