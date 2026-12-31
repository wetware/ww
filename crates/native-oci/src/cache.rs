//! Single writer, many offline readers. The OCI index is the only selection point.
use crate::{bounded, digest_hex, layout::Descriptor, JSON_LIMIT};
use anyhow::{ensure, Context, Result};
use rustix::fs::{open, Mode, OFlags};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{Read, Write},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};

pub(crate) struct Cache {
    path: PathBuf,
    _lock: File,
}

fn directory(path: &Path) -> Result<()> {
    if !path.try_exists()? {
        fs::DirBuilder::new().mode(0o700).create(path)?;
    }
    ensure!(
        path.symlink_metadata()?.is_dir(),
        "expected private OCI directory"
    );
    Ok(())
}

impl Cache {
    pub fn open(path: &Path) -> Result<Self> {
        directory(path)?;
        let lock = File::from(open(
            path,
            OFlags::DIRECTORY | OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::empty(),
        )?);
        lock.try_lock().context("OCI layout writer busy")?;
        let cache = Self {
            path: path.into(),
            _lock: lock,
        };
        let blobs = path.join("blobs");
        directory(&blobs)?;
        directory(&blobs.join("sha256"))?;
        // A killed writer can leave at most one incomplete file. Never infer
        // completion from its length or attempt to expose it to readers.
        let partial = cache.partial();
        if partial.try_exists()? {
            fs::remove_file(partial)?;
        }
        for (name, initial) in [
            ("oci-layout", r#"{"imageLayoutVersion":"1.0.0"}"#),
            ("index.json", r#"{"schemaVersion":2,"manifests":[]}"#),
        ] {
            let dest = path.join(name);
            if !dest.try_exists()? {
                cache.write(&dest, |mut out| Ok(out.write_all(initial.as_bytes())?))?;
            }
        }
        Ok(cache)
    }

    fn partial(&self) -> PathBuf {
        self.path.join(".ww-oci-partial")
    }

    fn write(&self, dest: &Path, write: impl FnOnce(File) -> Result<()>) -> Result<()> {
        let temp = self.partial();
        let file = File::create_new(&temp)?;
        let result = write(file).and_then(|_| Ok(fs::rename(&temp, dest)?));
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result
    }

    fn blob(&self, desc: &Descriptor) -> Result<PathBuf> {
        Ok(self
            .path
            .join("blobs/sha256")
            .join(digest_hex(&desc.digest)?))
    }

    pub fn contains(&self, desc: &Descriptor) -> Result<bool> {
        let path = self.blob(desc)?;
        match path.symlink_metadata() {
            Ok(m) => {
                ensure!(
                    m.is_file() && m.len() == desc.size as u64,
                    "invalid cached object"
                );
                Ok(true)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    pub fn store(&self, desc: &Descriptor, mut input: impl Read) -> Result<()> {
        let dest = self.blob(desc)?;
        self.write(&dest, |mut out| {
            let mut left = desc.size;
            let mut hash = Sha256::new();
            let mut buf = [0; 65536];
            while left != 0 {
                let max = left.min(buf.len());
                let n = input.read(&mut buf[..max])?;
                ensure!(n > 0, "short registry response");
                hash.update(&buf[..n]);
                out.write_all(&buf[..n])?;
                left -= n;
            }
            ensure!(
                input.read(&mut buf[..1])? == 0,
                "oversized registry response"
            );
            ensure!(
                hex::encode(hash.finalize()) == digest_hex(&desc.digest)?,
                "download digest mismatch"
            );
            Ok(())
        })
    }

    pub fn adopt_partial(&self, desc: &Descriptor) -> Result<()> {
        let partial = self.partial();
        let dest = self.blob(desc)?;
        let result = (|| -> Result<()> {
            let mut file = File::from(open(
                &partial,
                OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
                Mode::empty(),
            )?);
            let meta = file.metadata()?;
            ensure!(
                meta.is_file() && meta.len() == desc.size as u64,
                "invalid cached object"
            );
            let mut left = desc.size;
            let mut hash = Sha256::new();
            let mut buf = [0; 65536];
            while left != 0 {
                let max = left.min(buf.len());
                let n = file.read(&mut buf[..max])?;
                ensure!(n > 0, "short partial object");
                hash.update(&buf[..n]);
                left -= n;
            }
            ensure!(file.read(&mut buf[..1])? == 0, "oversized partial object");
            ensure!(
                hex::encode(hash.finalize()) == digest_hex(&desc.digest)?,
                "download digest mismatch"
            );
            fs::rename(&partial, &dest)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&partial);
        }
        result
    }

    // Publish both immutable entry points together so callers can later
    // verify just the selected manifest without resolving the index again.
    pub fn commit(&self, root: &Descriptor, selected: &Descriptor) -> Result<()> {
        let dest = self.path.join("index.json");
        let mut index: Value = serde_json::from_slice(&bounded(File::open(&dest)?, JSON_LIMIT)?)?;
        let entries = index["manifests"]
            .as_array_mut()
            .context("invalid cache index")?;
        let before = entries.len();
        for desc in [root, selected] {
            let mut matching = entries.iter().filter(|e| e["digest"] == desc.digest);
            if let Some(prior) = matching.next() {
                ensure!(
                    matching.next().is_none()
                        && prior["mediaType"] == desc.media_type
                        && prior["size"] == desc.size,
                    "inconsistent cached descriptor"
                );
            } else {
                entries.push(
                    json!({"mediaType":desc.media_type,"digest":desc.digest,"size":desc.size}),
                );
            }
        }
        if entries.len() == before {
            return Ok(());
        }
        let bytes = serde_json::to_vec(&index)?;
        ensure!(bytes.len() <= JSON_LIMIT, "layout index full");
        self.write(&dest, |mut out| Ok(out.write_all(&bytes)?))
    }
}
