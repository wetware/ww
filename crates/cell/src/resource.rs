//! Read a command operand once in the invoking process. The resulting bytes
//! carry no launch authority and require separate Host admission.
#![cfg(not(target_arch = "wasm32"))]

use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{ensure, Context, Result};
use ipfs::BootClient;

use crate::mount::{classify_resource, resolved_named_path, MountSource};
use crate::sched::MAX_COMPONENT_BYTES;

/// Read an explicit file. The IPNS record can contain its own subpath. Freeze
/// that path before fetching any bytes, so retries cannot select a new record.
/// A bare directory never selects a default executable.
pub async fn read_component(source: &str, client: &BootClient) -> Result<Vec<u8>> {
    let (root, components) = match classify_resource(source)? {
        MountSource::Local => {
            let path = if source == "~" || source.starts_with("~/") {
                dirs::home_dir()
                    .context("home directory is unavailable for ~ source")?
                    .join(source[1..].trim_start_matches('/'))
            } else {
                PathBuf::from(source)
            };
            return tokio::task::spawn_blocking(move || read_local(&path)).await?;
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
    for component in components {
        path.push('/');
        path.push_str(&component);
    }
    client
        .cat_bounded(&path, MAX_COMPONENT_BYTES)
        .await
        .with_context(|| {
            format!("reading command source {path:?}; select a file inside a directory")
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
    async fn local_file_is_bounded_and_never_requires_kubo() {
        let client = BootClient::one_attempt(
            ipfs::HttpClient::new("http://127.0.0.1:1".into()),
            std::time::Duration::from_secs(1),
        );
        let dir = tempfile::tempdir_in(".").unwrap();
        let path = dir.path().join("code.wasm");
        let source = path.to_str().unwrap();
        assert!(read_component(source, &client).await.is_err());
        assert!(read_component(dir.path().to_str().unwrap(), &client)
            .await
            .is_err());
        std::fs::write(&path, [0, 0xff, 0, 1]).unwrap();
        let cwd = std::env::current_dir().unwrap();
        for operand in [
            path.clone(),
            path.strip_prefix(&cwd).unwrap().to_owned(),
            Path::new(".").join(path.strip_prefix(&cwd).unwrap()),
        ] {
            assert_eq!(
                read_component(operand.to_str().unwrap(), &client)
                    .await
                    .unwrap(),
                [0, 0xff, 0, 1]
            );
        }
        std::fs::File::create(&path)
            .unwrap()
            .set_len(MAX_COMPONENT_BYTES as u64 + 1)
            .unwrap();
        assert!(read_component(source, &client)
            .await
            .unwrap_err()
            .to_string()
            .contains("exceeds"));
    }
}
