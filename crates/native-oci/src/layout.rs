use crate::{bounded, digest_hex, sha256, INDEX, INPUT_LIMIT, JSON_LIMIT, LAYOUT_VERSION_LIMIT};
use anyhow::{ensure, Context, Result};
use rustix::fs::{openat, Mode, OFlags, CWD};
use serde::de::IgnoredAny;
use serde::Deserialize;
use std::{fs::File, path::Path};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Version {
    image_layout_version: String,
}

pub(crate) fn validate_version(bytes: &[u8]) -> Result<()> {
    ensure!(bytes.len() <= LAYOUT_VERSION_LIMIT, "byte limit exceeded");
    let version: Version = serde_json::from_slice(bytes)?;
    ensure!(
        version.image_layout_version == "1.0.0",
        "unsupported OCI layout"
    );
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Index {
    schema_version: u32,
    media_type: Option<String>,
    manifests: Vec<Descriptor>,
    #[serde(rename = "annotations")]
    _annotations: Option<IgnoredAny>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Manifest {
    pub schema_version: u32,
    pub media_type: Option<String>,
    pub config: Descriptor,
    pub layers: Vec<Descriptor>,
    #[serde(rename = "annotations")]
    _annotations: Option<IgnoredAny>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Descriptor {
    pub media_type: String,
    pub digest: String,
    pub size: usize,
    platform: Option<Platform>,
    #[serde(rename = "annotations")]
    _annotations: Option<IgnoredAny>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Platform {
    architecture: String,
    os: String,
    variant: Option<String>,
}

impl Descriptor {
    pub fn root(media_type: String, digest: String, size: usize) -> Self {
        Self {
            media_type,
            digest,
            size,
            platform: None,
            _annotations: None,
        }
    }

    pub fn validate(&self) -> Result<()> {
        digest_hex(&self.digest)?;
        ensure!(self.matches_platform(), "descriptor platform mismatch");
        Ok(())
    }

    fn matches_platform(&self) -> bool {
        self.platform.as_ref().is_none_or(|p| {
            p.os == "linux"
                && p.architecture == "arm64"
                && p.variant.as_deref().is_none_or(|v| v == "v8")
        })
    }
}

impl Index {
    #[cfg(feature = "registry")]
    pub fn contains(&self, digest: &str) -> bool {
        self.manifests.iter().any(|d| d.digest == digest)
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.schema_version == 2 && self.media_type.as_deref().is_none_or(|m| m == INDEX),
            "unsupported index"
        );
        Ok(())
    }

    pub fn select(self, pin: Option<&str>) -> Result<Descriptor> {
        self.validate()?;
        let mut choices = self.manifests.into_iter().filter(|d| {
            pin.map_or(d.platform.is_some(), |digest| digest == d.digest) && d.matches_platform()
        });
        let choice = choices.next().context("missing pin or platform")?;
        ensure!(choices.next().is_none(), "ambiguous platform or pin");
        Ok(choice)
    }

    /// Select the single compatible descriptor and report whether the layout
    /// directly lists multiple manifests. In that case the selected descriptor
    /// needs an explicit platform so offline index selection agrees.
    pub fn select_root(self) -> Result<(Descriptor, bool)> {
        self.validate()?;
        let flat_index = self.manifests.len() > 1;
        if flat_index {
            // A nested index can be the sole root. Choosing just one child
            // of a mixed layout would lose its portable parent identity.
            ensure!(
                self.manifests
                    .iter()
                    .all(|d| d.media_type == crate::MANIFEST),
                "unsupported mixed or nested platform index"
            );
        }
        let mut choices = self.manifests.into_iter().filter(|d| d.matches_platform());
        let choice = choices.next().context("missing platform")?;
        ensure!(choices.next().is_none(), "ambiguous platform");
        ensure!(!flat_index || choice.platform.is_some(), "missing platform");
        Ok((choice, flat_index))
    }
}

pub(crate) struct Layout {
    blobs: File,
    remaining: usize,
}

const FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::CLOEXEC)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK);

fn read_file(dir: &File, name: &str, limit: usize) -> Result<Vec<u8>> {
    let file = File::from(openat(dir, name, FLAGS, Mode::empty())?);
    ensure!(file.metadata()?.is_file(), "expected regular file");
    bounded(file, limit)
}

impl Layout {
    pub fn open(path: &Path) -> Result<(Self, Index)> {
        let flags = FLAGS | OFlags::DIRECTORY;
        let dir = File::from(openat(CWD, path, flags, Mode::empty())?);
        validate_version(&read_file(&dir, "oci-layout", LAYOUT_VERSION_LIMIT)?)?;
        let index: Index = serde_json::from_slice(&read_file(&dir, "index.json", JSON_LIMIT)?)?;
        index.validate()?;
        let blobs = openat(&dir, "blobs", flags, Mode::empty())?;
        let blobs = openat(blobs, "sha256", flags, Mode::empty())?.into();
        Ok((
            Self {
                blobs,
                remaining: INPUT_LIMIT,
            },
            index,
        ))
    }

    pub fn layer(&self, desc: &Descriptor) -> Result<File> {
        let file = File::from(openat(
            &self.blobs,
            digest_hex(&desc.digest)?,
            FLAGS,
            Mode::empty(),
        )?);
        let meta = file.metadata()?;
        ensure!(
            meta.is_file() && meta.len() == desc.size as u64,
            "invalid layer size or type"
        );
        Ok(file)
    }

    pub fn blob(&mut self, desc: &Descriptor, limit: usize) -> Result<Vec<u8>> {
        ensure!(desc.matches_platform(), "descriptor platform mismatch");
        ensure!(
            desc.size <= limit && desc.size <= self.remaining,
            "blob byte limit"
        );
        self.remaining -= desc.size;
        let name = digest_hex(&desc.digest)?;
        let bytes =
            read_file(&self.blobs, name, desc.size).with_context(|| format!("blob {name}"))?;
        ensure!(bytes.len() == desc.size, "blob size mismatch");
        ensure!(sha256(&bytes) == desc.digest, "blob digest mismatch");
        Ok(bytes)
    }
}
