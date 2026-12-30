//! Evidence for the managed bottom layer only. Composition, live generation
//! checks and operator approval of overrides are separate decisions.
pub(crate) mod selection;
pub(crate) use selection::Installed;

use super::{digest, proof, startup_guard_at, upgrade_cmd, Baseline, Receipt};
use anyhow::{ensure, Context, Result};
use cid::Cid;
use std::{collections::BTreeMap, path::Path};
use tokio::sync::watch;
use ww::cell::{
    image::{self, CapturedSource, ResolvedMounts},
    mount::Mount,
};
use ww::release::descriptor::DeploymentArtifact;

/// Held with the deployment. The published UnixFS root can use a different
/// encoding from the release DAG. Neither CID denotes the effective overlay.
pub(crate) struct Provenance {
    descriptor: Cid,
    signed: DeploymentArtifact,
    captured: Cid,
    images: BTreeMap<String, Cid>,
}

impl Provenance {
    pub(crate) fn trace(&self) {
        tracing::debug!(
            descriptor = %self.descriptor, signed = %self.signed.root,
            captured = %self.captured, files = self.signed.files.len(),
            "Authenticated installed FHS capture"
        );
    }
}

pub(crate) async fn resolve(
    mounts: &[Mount],
    has_baseline: bool,
    client: &ipfs::BootClient,
    transaction: &cache::ForegroundTransaction,
    authoritative_head: bool,
    cancel: &mut watch::Receiver<bool>,
) -> Result<(ResolvedMounts, Option<Provenance>)> {
    let (lock, candidate) = prepare(dirs::home_dir(), mounts, has_baseline)?;
    // Only the designated local baseline can be source zero. Overlapping
    // mounts also require the lock, but can never inherit this evidence.
    let (resolved, checked) = image::resolve_frozen_mounts_checked(
        mounts,
        client,
        transaction,
        authoritative_head,
        cancel,
        lock,
        move |sources| {
            let Some((home, receipt)) = candidate else {
                return Ok(None);
            };
            let source = sources.first().context("missing managed FHS capture")?;
            match authenticate(&home, &receipt, source) {
                Ok(evidence) => {
                    // Authenticated execution consumers can select only a
                    // compatible inventory. An overlay is checked separately
                    // against these exact signed digests at selection time.
                    if evidence.is_some() {
                        for entry in source.entries() {
                            if ww::packaging::execution_role(&entry.path) {
                                let data = entry.data.as_ref().context("missing execution role")?;
                                ww::packaging::verify_execution_generation(data).with_context(
                                    || format!("unpaired installed {}", entry.path),
                                )?;
                            }
                        }
                    }
                    Ok(evidence.map(|(descriptor, signed)| {
                        // Compute bytecode identities from the same authenticated
                        // capture. Never reopen paths for an issuance ceiling.
                        let images = source
                            .entries()
                            .iter()
                            .filter_map(|entry| {
                                let data = entry.data.as_ref()?;
                                (entry.path.ends_with(".wasm")
                                    && data.len() <= ww::cell::sched::MAX_COMPONENT_BYTES)
                                    .then(|| {
                                        (entry.path.clone(), ww::cell::routing_key::derive(data))
                                    })
                            })
                            .collect();
                        (descriptor, signed, images)
                    }))
                }
                Err(error) => {
                    // Ordinary boot requires local ownership, not a release
                    // keyring. Authenticated consumers must require evidence.
                    tracing::warn!(%error, "Installed FHS capture has no authenticated provenance");
                    Ok(None)
                }
            }
        },
    )
    .await?;
    let provenance = checked
        .flatten()
        .map(|(descriptor, signed, images)| Provenance {
            images,
            descriptor,
            signed,
            captured: resolved.mounts[0].cid(),
        });
    Ok((resolved, provenance))
}

type Candidate = (std::path::PathBuf, Receipt);

fn prepare(
    home: Option<std::path::PathBuf>,
    mounts: &[Mount],
    has_baseline: bool,
) -> Result<(Option<super::FhsGuard<'static>>, Option<Candidate>)> {
    let Some(home) = home else {
        return Ok((None, None));
    };
    let Some(guard) = startup_guard_at(&home, mounts)? else {
        return Ok((None, None));
    };
    let managed = has_baseline
        && mounts.first().is_some_and(|mount| {
            mount.is_root() && Path::new(&mount.source) == home.join(".ww/fhs")
        });
    let candidate = guard
        .receipt
        .filter(|_| managed)
        .map(|receipt| (home, receipt));
    Ok((Some(guard.lock), candidate))
}

fn authenticate(
    home: &Path,
    receipt: &Receipt,
    source: &CapturedSource,
) -> Result<Option<(Cid, DeploymentArtifact)>> {
    let root = home.join(".ww");
    let Baseline::Signed(reference) = Baseline::read(&root)? else {
        return Ok(None);
    };
    let keys = upgrade_cmd::default_keyring_path(home)?;
    let (descriptor, selection) = proof::authenticate(&root, &reference, &keys)?;
    let signed = selection.deployment();
    ensure!(
        source.digests().len() == signed.files.len()
            && receipt.fhs_hashes().count() == signed.files.len(),
        "managed FHS capture differs from signed inventory"
    );
    let files: BTreeMap<_, _> = source
        .entries()
        .iter()
        .filter_map(|entry| Some((entry.path.as_str(), entry.data.as_ref()?)))
        .collect();
    let owned: BTreeMap<_, _> = receipt.fhs_hashes().collect();
    for file in signed.artifacts() {
        let path = file
            .path
            .strip_prefix("fhs/")
            .context("invalid signed FHS path")?;
        let bytes = files
            .get(path)
            .context("missing signed file in FHS capture")?;
        ensure!(
            bytes.len() as u64 == file.size && source.digests().get(path) == Some(&file.sha256),
            "captured FHS file differs from signed inventory"
        );
        ensure!(
            owned
                .get(file.path.as_str())
                .is_some_and(|hash| **hash == digest(bytes)),
            "captured FHS file differs from installation receipt"
        );
    }
    Ok(Some((descriptor, signed.clone())))
}

#[cfg(test)]
mod tests;
