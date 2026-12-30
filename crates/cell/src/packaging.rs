//! Stage the FHS from an explicit source list. Check the producer inventory
//! before signing, and the authenticated file set before installation.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub use fhs::{
    validate_paths, AUTH_PATH, DISCOVERY_PATH, KERNEL_PATH, MAX_FILES, MAX_FILE_SIZE,
    MAX_TOTAL_SIZE, STATUS_PATH,
};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Manifest<T> {
    version: u32,
    files: Vec<T>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Source {
    path: String,
    source: PathBuf,
    // Optional Make prerequisite for locally built components.
    #[serde(rename = "build")]
    _build: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct File {
    path: String,
    size: u64,
    sha256: String,
}

fn read_manifest<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Vec<T>> {
    let manifest: Manifest<T> = serde_json::from_slice(&read_bounded(path, 1 << 20)?)?;
    ensure!(manifest.version == 1, "unsupported FHS manifest version");
    Ok(manifest.files)
}

/// Only execution-aware roles need this ABI. Plain Wasm commands and Glia
/// stages without a Wetware execution client keep their existing identities.
pub fn execution_role(path: &str) -> bool {
    matches!(
        path,
        KERNEL_PATH
            | AUTH_PATH
            | STATUS_PATH
            | DISCOVERY_PATH
            | "bin/glia/driver.wasm"
            | "bin/glia/shell.wasm"
    )
}

/// The custom section is covered by the verified component digest. Check
/// compatibility only after authenticating the selected file. A declaration
/// cannot authorize the file or attest to a capability supplied by its guest.
pub fn verify_execution_generation(bytes: &[u8]) -> Result<()> {
    ensure!(
        wasmparser::Parser::is_component(bytes),
        "expected an execution component"
    );
    let mut found = false;
    for payload in wasmparser::Parser::new(0).parse_all(bytes) {
        if let wasmparser::Payload::CustomSection(section) = payload? {
            if section.name() == "ww.execution" {
                ensure!(
                    !found && section.data() == authority::EXECUTION_GENERATION,
                    "incompatible execution generation"
                );
                found = true;
            }
        }
    }
    ensure!(found, "missing execution generation");
    Ok(())
}

/// Check file sizes and static component contracts. No guest executes here.
pub fn validate_files(files: &BTreeMap<String, Vec<u8>>) -> Result<()> {
    validate_paths(&files.keys().map(String::as_str).collect::<Vec<_>>())?;
    check_sizes(files.values().map(|bytes| bytes.len() as u64))?;
    let kernel = &files[KERNEL_PATH];
    let status = &files[STATUS_PATH];
    ensure!(
        kernel != status,
        "bin/status.wasm duplicates boot/kernel.wasm"
    );
    let (runtime, _clock) = crate::engine::runtime_engine()?;
    crate::proc::ValidatedKernel::compile(&runtime, kernel)
        .context("invalid packaged boot/kernel.wasm")?;
    for (path, bytes) in files {
        if execution_role(path) {
            verify_execution_generation(bytes)
                .with_context(|| format!("unpaired packaged {path}"))?;
        }
        if path != KERNEL_PATH && path.ends_with(".wasm") {
            ensure!(
                bytes != kernel && (path == STATUS_PATH || bytes != status),
                "duplicate runtime component: {path}"
            );
            crate::proc::validate_component(&runtime, bytes)
                .with_context(|| format!("invalid packaged {path}"))?;
        }
    }
    Ok(())
}

fn check_sizes(sizes: impl Iterator<Item = u64>) -> Result<()> {
    let mut total = 0;
    for size in sizes {
        ensure!((1..=MAX_FILE_SIZE).contains(&size), "invalid FHS file size");
        total += size;
        ensure!(total <= MAX_TOTAL_SIZE, "FHS exceeds total size limit");
    }
    Ok(())
}

fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let metadata = path
        .symlink_metadata()
        .with_context(|| format!("missing payload: {}", path.display()))?;
    ensure!(metadata.is_file(), "not a regular file: {}", path.display());
    ensure!(
        (1..=limit).contains(&metadata.len()),
        "invalid size: {}",
        path.display()
    );
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(metadata.len() + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == metadata.len(),
        "size changed: {}",
        path.display()
    );
    Ok(bytes)
}

pub fn read_payload(path: &Path) -> Result<Vec<u8>> {
    read_bounded(path, MAX_FILE_SIZE)
}

/// Only directories implied by file paths are permitted. Check the entire
/// layout before reading or writing any paths under root, including symlinks.
fn check_layout(root: &Path, paths: &[&str]) -> Result<()> {
    ensure!(root.symlink_metadata()?.is_dir(), "invalid FHS directory");
    let directories: BTreeSet<_> = paths
        .iter()
        .flat_map(|path| Path::new(path).ancestors().skip(1))
        .collect();
    for entry in walkdir::WalkDir::new(root).min_depth(1).follow_links(false) {
        let entry = entry?;
        let relative = entry.path().strip_prefix(root)?;
        ensure!(
            (entry.file_type().is_dir() && directories.contains(relative))
                || (entry.file_type().is_file()
                    && paths.contains(&relative.to_str().context("non-UTF8 FHS path")?)),
            "unexpected path or file type in publishable FHS: {}",
            relative.display()
        );
    }
    Ok(())
}

fn verify_contents(root: &Path, files: &BTreeMap<String, Vec<u8>>) -> Result<()> {
    check_layout(root, &files.keys().map(String::as_str).collect::<Vec<_>>())?;
    for (path, bytes) in files {
        ensure!(
            read_bounded(&root.join(path), bytes.len() as u64)? == *bytes,
            "stale or mismatched {path}"
        );
    }
    Ok(())
}

pub fn verify_tree(root: &Path, files: &BTreeMap<String, Vec<u8>>) -> Result<()> {
    validate_files(files)?;
    verify_contents(root, files)
}

/// Verify an exact producer archive against its inventory before admission.
pub fn verify_inventory(inventory: &Path, root: &Path) -> Result<BTreeMap<String, Vec<u8>>> {
    let entries = read_manifest::<File>(inventory)?;
    let paths = entries
        .iter()
        .map(|entry| entry.path.as_str())
        .collect::<Vec<_>>();
    validate_paths(&paths)?;
    check_sizes(entries.iter().map(|entry| entry.size))?;
    check_layout(root, &paths)?;
    let mut files = BTreeMap::new();
    for entry in entries {
        let bytes = read_bounded(&root.join(&entry.path), entry.size)?;
        ensure!(
            entry.size == bytes.len() as u64 && entry.sha256 == hex::encode(Sha256::digest(&bytes)),
            "FHS inventory mismatch: {}",
            entry.path
        );
        files.insert(entry.path, bytes);
    }
    validate_files(&files)?;
    Ok(files)
}

fn replace(destination: &Path, bytes: &[u8]) -> Result<()> {
    let parent = destination.parent().context("payload has no parent")?;
    fs::create_dir_all(parent)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temporary
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o644))?;
    }
    temporary.as_file().sync_all()?;
    temporary.persist(destination)?;
    Ok(())
}

/// Replace files atomically, then write the inventory outside the FHS.
pub fn stage_fhs(sources: &Path, inventory: &Path, root: &Path) -> Result<()> {
    let entries = read_manifest::<Source>(sources)?;
    let paths = entries
        .iter()
        .map(|entry| entry.path.as_str())
        .collect::<Vec<_>>();
    validate_paths(&paths)?;
    ensure!(
        !inventory.starts_with(root),
        "inventory belongs outside FHS"
    );
    if root.symlink_metadata().is_ok() {
        check_layout(root, &paths)?;
    }
    let mut files = BTreeMap::new();
    let mut remaining = MAX_TOTAL_SIZE;
    for entry in entries {
        let bytes = read_bounded(&entry.source, MAX_FILE_SIZE.min(remaining))?;
        remaining -= bytes.len() as u64;
        files.insert(entry.path, bytes);
    }
    validate_files(&files)?;
    let mut manifest = Manifest {
        version: 1,
        files: Vec::new(),
    };
    for (path, bytes) in &files {
        replace(&root.join(path), bytes)?;
        manifest.files.push(File {
            path: path.clone(),
            size: bytes.len() as u64,
            sha256: hex::encode(Sha256::digest(bytes)),
        });
    }
    verify_contents(root, &files)?;
    replace(inventory, &serde_json::to_vec_pretty(&manifest)?)
}

#[cfg(test)]
mod generation_tests {
    use super::*;
    #[test]
    fn generation_is_unique_and_exact() {
        let mut bytes = b"\0asm\x0d\0\x01\0".to_vec();
        assert!(verify_execution_generation(&bytes).is_err());
        let mut marker = b"\0\x15\x0cww.execution".to_vec();
        marker.extend(authority::EXECUTION_GENERATION);
        bytes.extend(&marker);
        verify_execution_generation(&bytes).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        assert!(verify_execution_generation(&bytes).is_err());
        *bytes.last_mut().unwrap() ^= 1;
        bytes.extend(marker);
        assert!(verify_execution_generation(&bytes).is_err());
    }
}
