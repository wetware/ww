//! Shared inventory policy for the release descriptor and package staging.
//! All paths passed here are relative to the FHS root.

use anyhow::{ensure, Result};

pub const KERNEL_PATH: &str = "boot/kernel.wasm";
pub const AUTH_PATH: &str = "boot/auth.wasm";
pub const DISCOVERY_PATH: &str = "boot/discovery.wasm";
pub const STATUS_PATH: &str = "bin/status.wasm";
pub const MAX_FILES: usize = 128;
pub const MAX_FILE_SIZE: u64 = 256 << 20;
pub const MAX_TOTAL_SIZE: u64 = 1 << 30;

/// Validate raw paths before joining, normalizing or collecting into a map.
pub fn validate_paths(paths: &[&str]) -> Result<()> {
    ensure!(paths.len() <= MAX_FILES, "too many FHS files");
    ensure!(
        paths.windows(2).all(|pair| pair[0] < pair[1]),
        "duplicate or unsorted FHS paths"
    );
    for path in paths {
        ensure!(
            path.len() <= 255 - "fhs/".len()
                && path.split('/').count() <= 60
                && path.split('/').all(|part| {
                    part.starts_with(|c: char| c.is_ascii_alphanumeric())
                        && !part.ends_with('.')
                        && part.bytes().all(|c| {
                            c.is_ascii_lowercase() || c.is_ascii_digit() || b"_.-".contains(&c)
                        })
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
    for required in [KERNEL_PATH, STATUS_PATH] {
        ensure!(
            paths.contains(&required),
            "missing required FHS file: {required}"
        );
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
            "bin/A",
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
}
