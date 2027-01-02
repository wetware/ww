//! Adapter for system.capnp ContainerImage. Neither constructor grants access.
use crate::{digest_hex, DescriptorRecord, VerifiedImage};
use anyhow::{ensure, Context, Result};
use cid::{multihash::Multihash, Cid, Version};

pub const PLATFORM: &str = "linux/arm64";
const RAW: u64 = 0x55;
const SHA2_256: u64 = 0x12;

/// Encode the digest of exact OCI object bytes without rehashing it.
/// The descriptor graph establishes whether the object is an index or manifest.
pub fn digest_cid(digest: &str) -> Result<Cid> {
    let bytes = hex::decode(digest_hex(digest)?)?;
    let hash = Multihash::wrap(SHA2_256, &bytes).context("invalid SHA-256 digest")?;
    Ok(Cid::new_v1(RAW, hash))
}

/// Prepared branch identity only. The Host resolves one approved profile within
/// the grant and separately checks its distribution and prepared store pins.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct ContainerImage {
    manifest: Cid,
}

impl ContainerImage {
    /// Wrap an already selected manifest digest without hashing it again.
    /// The caller must establish that it identifies a manifest, not an index.
    pub fn from_digest(manifest_digest: &str, platform: &str) -> Result<Self> {
        ensure!(platform == PLATFORM, "unsupported platform");
        Ok(Self {
            manifest: digest_cid(manifest_digest)?,
        })
    }

    /// Require one canonical binary CIDv1/raw/SHA2-256 and explicit platform.
    pub fn from_wire(bytes: &[u8], platform: &str) -> Result<Self> {
        ensure!(platform == PLATFORM, "unsupported platform");
        ensure!(bytes.len() == 36, "invalid manifest CID length");
        let manifest = Cid::try_from(bytes)?;
        ensure!(
            manifest.version() == Version::V1
                && manifest.codec() == RAW
                && manifest.hash().code() == SHA2_256
                && manifest.hash().size() == 32
                && manifest.to_bytes() == bytes,
            "invalid manifest CID"
        );
        Ok(Self { manifest })
    }

    pub fn manifest(&self) -> Cid {
        self.manifest
    }

    pub fn platform(&self) -> &'static str {
        PLATFORM
    }
}

impl VerifiedImage {
    pub fn container_image(&self) -> Result<ContainerImage> {
        ContainerImage::from_digest(&self.manifest_digest, &self.platform)
    }
}

impl DescriptorRecord {
    pub fn container_image(&self) -> Result<ContainerImage> {
        ContainerImage::from_digest(&self.manifest_digest, &self.platform)
    }
}
