//! Read a command operand once in the invoking process. The resulting bytes
//! carry no launch authority and require separate Host admission.
#![cfg(not(target_arch = "wasm32"))]

use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{ensure, Context, Result};
use cid::Cid;
use ipfs::{cid_identity::parse_cid, BootClient};

use crate::mount::{classify_resource, resolved_named_path, MountSource, MAX_SOURCE_COMPONENTS};
use crate::sched::MAX_COMPONENT_BYTES;

pub const DIRECTORY_ENTRY: &str = "main.wasm";

#[derive(Debug, PartialEq, Eq)]
pub enum ComponentSource {
    Local(PathBuf),
    Immutable {
        root: Cid,
        components: Vec<String>,
    },
    Named {
        name: String,
        components: Vec<String>,
    },
}

#[derive(Debug)]
pub struct ResolvedComponent {
    pub bytes: Vec<u8>,
    pub unixfs: Option<UnixFsExecutable>,
    pub argv0: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct UnixFsExecutable {
    pub root: Cid,
    /// Relative to `root`. Empty when `root` is the executable file.
    pub entry: String,
    pub file: Cid,
}

/// Return a local command path without opening it. Reserved addresses and
/// bare CIDs use the same grammar as `resolve_component`.
pub fn local_path(source: &str) -> Result<Option<PathBuf>> {
    match classify_resource(source)? {
        MountSource::Local => expand_local(source).map(Some),
        _ => Ok(None),
    }
}

fn expand_local(source: &str) -> Result<PathBuf> {
    if source == "~" || source.starts_with("~/") {
        Ok(dirs::home_dir()
            .context("home directory is unavailable for ~ source")?
            .join(source[1..].trim_start_matches('/')))
    } else {
        Ok(PathBuf::from(source))
    }
}

/// Classify one explicit command operand with the existing source grammar.
pub fn classify_operand(source: &str) -> Result<ComponentSource> {
    Ok(match classify_resource(source)? {
        MountSource::Local => ComponentSource::Local(expand_local(source)?),
        MountSource::Immutable { root, components } => {
            ComponentSource::Immutable { root, components }
        }
        MountSource::Named { name, components } => ComponentSource::Named { name, components },
    })
}

/// Append a caller subpath to one resolved immutable IPNS target.
pub fn resolve_named_path(resolved: &str, components: Vec<String>) -> Result<(Cid, Vec<String>)> {
    resolved_named_path(resolved, components)
}

/// Read a classified local component once with the regular-file and size checks.
pub async fn read_local_component(path: PathBuf) -> Result<Vec<u8>> {
    tokio::task::spawn_blocking(move || read_local(&path)).await?
}

/// Read one named candidate from an existing local command directory.
/// Only an absent candidate yields `None`. A missing or non-directory entry
/// and any unreadable candidate fail the search.
pub async fn read_local_command(dir: PathBuf, name: &str) -> Result<Option<Vec<u8>>> {
    let name = name.to_owned();
    tokio::task::spawn_blocking(move || read_local_command_sync(&dir, &name)).await?
}

fn read_local_command_sync(dir: &Path, name: &str) -> Result<Option<Vec<u8>>> {
    let metadata = std::fs::metadata(dir)
        .with_context(|| format!("inspect command search directory {}", dir.display()))?;
    ensure!(
        metadata.is_dir(),
        "command search entry {} is not a directory",
        dir.display()
    );
    let path = dir.join(format!("{name}.wasm"));
    let fd = match rustix::fs::open(
        &path,
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::NONBLOCK | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("opening command source {}", path.display()))
        }
    };
    let file = std::fs::File::from(fd);
    ensure!(
        file.metadata()?.is_file(),
        "command source {} is not a regular file; select a file inside a directory",
        path.display()
    );
    let mut bytes = Vec::new();
    file.take(MAX_COMPONENT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= MAX_COMPONENT_BYTES,
        "command source exceeds {MAX_COMPONENT_BYTES} bytes"
    );
    Ok(Some(bytes))
}

/// Read a local or UnixFS executable. Freeze IPNS once before inspecting the
/// immutable path. When that path is a directory, select its immediate entry.
pub async fn resolve_component(source: &str, client: &BootClient) -> Result<ResolvedComponent> {
    let (root, mut components) = match classify_resource(source)? {
        MountSource::Local => {
            let bytes = read_local_component(expand_local(source)?).await?;
            return Ok(ResolvedComponent {
                bytes,
                unixfs: None,
                argv0: source.to_owned(),
            });
        }
        MountSource::Immutable { root, components } => (root, components),
        MountSource::Named { name, components } => {
            let resolved = client
                .name_resolve(&name)
                .await
                .with_context(|| format!("resolving IPNS name {name:?}"))?;
            resolved_named_path(&resolved, components)?
        }
    };
    let mut path = format!("/ipfs/{root}");
    for component in &components {
        path.push('/');
        path.push_str(component);
    }
    let mut stat = client
        .unixfs_stat(&path)
        .await
        .with_context(|| format!("inspect UnixFS source {path:?}"))?;
    let mut argv0 = source.to_owned();
    if stat.entry_type == "directory" {
        ensure!(
            components.len() < MAX_SOURCE_COMPONENTS,
            "directory entry point exceeds source path depth limit"
        );
        path.push('/');
        path.push_str(DIRECTORY_ENTRY);
        components.push(DIRECTORY_ENTRY.to_owned());
        argv0 = if source.starts_with("/ipfs/") || source.starts_with("/ipns/") {
            format!("{source}/{DIRECTORY_ENTRY}")
        } else {
            format!("/ipfs/{source}/{DIRECTORY_ENTRY}")
        };
        classify_resource(&argv0).context("invalid directory entry point operand")?;
        stat = client
            .unixfs_stat(&path)
            .await
            .with_context(|| format!("inspect UnixFS directory entry point {path:?}"))?;
    }
    ensure!(
        stat.entry_type == "file",
        "UnixFS executable {path:?} must be a file, found {}",
        stat.entry_type
    );
    let file = parse_cid(&stat.hash).context("invalid UnixFS executable CID")?;
    let bytes = client
        .cat_bounded(&path, MAX_COMPONENT_BYTES)
        .await
        .with_context(|| format!("read UnixFS executable {path:?}"))?;
    Ok(ResolvedComponent {
        bytes,
        unixfs: Some(UnixFsExecutable {
            root,
            entry: components.join("/"),
            file,
        }),
        argv0,
    })
}

fn read_local(path: &Path) -> Result<Vec<u8>> {
    // Open nonblocking so a FIFO cannot stall the CLI before fstat.
    let fd = rustix::fs::open(
        path,
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::NONBLOCK | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .with_context(|| format!("opening command source {}", path.display()))?;
    let file = std::fs::File::from(fd);
    ensure!(
        file.metadata()?.is_file(),
        "command source {} is not a regular file; select a file inside a directory",
        path.display()
    );
    let mut bytes = Vec::new();
    file.take(MAX_COMPONENT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= MAX_COMPONENT_BYTES,
        "command source exceeds {MAX_COMPONENT_BYTES} bytes"
    );
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn local_command_lookup_distinguishes_absence_from_invalid_entries() {
        let temp = tempfile::tempdir_in(".").unwrap();
        let bin = temp.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        assert_eq!(
            read_local_command(bin.clone(), "missing").await.unwrap(),
            None
        );
        std::fs::write(bin.join("app.wasm"), b"bytes").unwrap();
        assert_eq!(
            read_local_command(bin.clone(), "app").await.unwrap(),
            Some(b"bytes".to_vec())
        );
        assert!(read_local_command(temp.path().join("absent"), "app")
            .await
            .is_err());
        let file = temp.path().join("file");
        std::fs::write(&file, b"x").unwrap();
        assert!(read_local_command(file, "app").await.is_err());
        std::fs::create_dir(bin.join("dir.wasm")).unwrap();
        assert!(read_local_command(bin, "dir").await.is_err());
    }

    #[test]
    fn operand_classification_preserves_explicit_forms() {
        let cid = Cid::new_v1(
            0x70,
            cid::multihash::Multihash::wrap(0x12, &[0xab; 32]).unwrap(),
        );
        assert_eq!(
            classify_operand(&format!("/ipfs/{cid}/app.wasm")).unwrap(),
            ComponentSource::Immutable {
                root: cid,
                components: vec!["app.wasm".into()],
            }
        );
        assert_eq!(
            classify_operand(&cid.to_string()).unwrap(),
            ComponentSource::Immutable {
                root: cid,
                components: vec![],
            }
        );
        assert_eq!(
            classify_operand("/ipns/example/app.wasm").unwrap(),
            ComponentSource::Named {
                name: "example".into(),
                components: vec!["app.wasm".into()],
            }
        );
        assert_eq!(
            classify_operand("./app.wasm").unwrap(),
            ComponentSource::Local(PathBuf::from("./app.wasm"))
        );
        assert!(classify_operand("/ipld/app.wasm").is_err());
        assert!(classify_operand("").is_err());
    }

    #[tokio::test]
    async fn local_file_is_bounded_and_never_requires_kubo() {
        let client = BootClient::one_attempt(
            ipfs::HttpClient::new("http://127.0.0.1:1".into()),
            std::time::Duration::from_secs(1),
        );
        let dir = tempfile::tempdir_in(".").unwrap();
        let path = dir.path().join("code.wasm");
        let source = path.to_str().unwrap();
        assert!(resolve_component(source, &client).await.is_err());
        assert!(resolve_component(dir.path().to_str().unwrap(), &client)
            .await
            .is_err());
        std::fs::write(&path, [0, 0xff, 0, 1]).unwrap();
        let cwd = std::env::current_dir().unwrap();
        for operand in [
            path.clone(),
            path.strip_prefix(&cwd).unwrap().to_owned(),
            Path::new(".").join(path.strip_prefix(&cwd).unwrap()),
        ] {
            let source = operand.to_str().unwrap();
            let resolved = resolve_component(source, &client).await.unwrap();
            assert_eq!(resolved.bytes, [0, 0xff, 0, 1]);
            assert_eq!(resolved.argv0, source);
            assert!(resolved.unixfs.is_none());
        }
        std::fs::File::create(&path)
            .unwrap()
            .set_len(MAX_COMPONENT_BYTES as u64 + 1)
            .unwrap();
        assert!(resolve_component(source, &client)
            .await
            .unwrap_err()
            .to_string()
            .contains("exceeds"));
    }
}
