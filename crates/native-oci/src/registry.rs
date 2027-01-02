//! Public, read-only OCI Distribution pulls. No tag history or execution policy.
#[cfg(test)]
mod tests;
mod transport;

use crate::{
    cache::Cache,
    layout::{Descriptor, Layout},
    pinned, sha256,
    verify::{repository, verify, VerifiedImage},
    JSON_LIMIT,
};
use anyhow::{ensure, Context, Result};
use reqwest::{blocking::Client, Url};
use serde::Serialize;
use std::path::Path;
use transport::Session;

#[derive(Debug, Serialize)]
pub struct Pull {
    pub image: VerifiedImage,
    /// Successful object response bodies, excluding authentication.
    pub downloaded_bytes: u64,
    pub reused_bytes: u64,
}

/// Blocking client. Construct and use on a blocking worker, outside an async runtime.
pub struct Registry {
    client: Client,
    endpoint: Option<(String, Url)>,
}

fn reference(input: &str) -> Result<(&str, &str, bool)> {
    if input.contains('@') {
        let (repo, digest) = pinned(input)?;
        return Ok((repo, digest, true));
    }
    let (repo, tag) = input
        .rsplit_once(':')
        .context("explicit tag or digest required")?;
    ensure!(
        (1..=128).contains(&tag.len())
            && !tag.starts_with(['.', '-'])
            && tag
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
        "invalid tag"
    );
    Ok((repo, tag, false))
}

impl Registry {
    pub fn new() -> Result<Self> {
        Ok(Self {
            client: transport::client()?,
            endpoint: None,
        })
    }

    /// Associate one registry authority with a trusted HTTPS Distribution origin.
    /// Other authorities resolve directly. Never infer a provider from a name.
    pub fn with_endpoint(mut self, registry: &str, endpoint: &str) -> Result<Self> {
        let url = Url::parse(endpoint)?;
        transport::check_url(&url, true)?;
        ensure!(
            url.path() == "/" && url.query().is_none(),
            "expected registry origin"
        );
        self.endpoint = Some((registry.to_owned(), url));
        Ok(self)
    }

    #[cfg(test)]
    fn for_test(endpoint: &str) -> Result<Self> {
        Self::new()?.with_endpoint("example.test", endpoint)
    }

    /// Resolve tags afresh. Digest references can reuse a previously verified
    /// branch. Supply a private, caller-owned directory dedicated to OCI pulls.
    pub fn pull(&mut self, path: &Path, input: &str, platform: &str) -> Result<Pull> {
        self.pull_guarded(path, input, platform, || Ok(()))
    }

    /// Check admission before fetching each dependency. Hold the returned
    /// guard across index publication, never across network operations.
    pub fn pull_guarded<G>(
        &mut self,
        path: &Path,
        input: &str,
        platform: &str,
        admit: impl Fn() -> Result<G>,
    ) -> Result<Pull> {
        drop(admit()?);
        ensure!(platform == crate::PLATFORM, "unsupported platform");
        let (repo, target, immutable) = reference(input)?;
        let (authority, name) = repository(repo)?;
        let origin = match &self.endpoint {
            Some((alias, origin)) if alias == authority => origin.clone(),
            _ => Url::parse(&format!("https://{authority}/"))?,
        };
        let mut session = Session::new(&self.client, origin, name);
        let cache = Cache::open(path)?;
        let (layout, index) = Layout::open(path)?;
        let mut downloaded_bytes = 0;
        let mut reused_bytes = 0;
        let root = if immutable && index.contains(target) {
            let root = index.select(Some(target))?;
            if cache.contains(&root)? {
                reused_bytes += root.size as u64;
            } else {
                // An admitted descriptor can outlive its blob. Recover only the
                // exact pin, and let store check the digest before publication.
                ensure!(root.size <= JSON_LIMIT, "JSON byte limit");
                let (media, bytes) = session.manifest(&root.digest)?;
                ensure!(
                    media == root.media_type && bytes.len() == root.size,
                    "root descriptor mismatch"
                );
                cache.store(&root, &bytes[..])?;
                downloaded_bytes += root.size as u64;
            }
            root
        } else {
            let (media, bytes) = session.manifest(target)?;
            let digest = sha256(&bytes);
            ensure!(!immutable || digest == target, "requested digest mismatch");
            let root = Descriptor::root(media, digest, bytes.len());
            if !cache.contains(&root)? {
                cache.store(&root, &bytes[..])?;
            }
            downloaded_bytes += bytes.len() as u64;
            root
        };
        let pin = format!("{repo}@{}", root.digest);
        let (image, selected) = verify(layout, &root, &pin, |desc| {
            drop(admit()?);
            if desc.digest == root.digest {
                return Ok(());
            }
            if cache.contains(desc)? {
                reused_bytes += desc.size as u64;
            } else {
                let reader = session.object(desc)?;
                cache.store(desc, reader)?;
                downloaded_bytes += desc.size as u64;
            }
            Ok(())
        })?;
        let _publication = admit()?;
        cache.commit(&root, &selected)?;
        Ok(Pull {
            image,
            downloaded_bytes,
            reused_bytes,
        })
    }
}
