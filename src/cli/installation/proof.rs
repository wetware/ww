//! Private association of the managed FHS with its signed release. No
//! relationship to the current native release, overlays or a running epoch.
use super::{durable, upgrade_cmd, ReleaseArgs};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;
use ww::release::{
    auth::TrustedKeys,
    descriptor::{Selection, COMPATIBILITY_PROFILE},
};
use ww::upgrade::provenance::{IndependentTrustSource, ProofReference};

pub(super) const ACTIVE: &str = "fhs-release.json";

/// A legacy receipt or manifest-only bootstrap has no descriptor binding.
/// Require an explicit before state in new journals, even for that case.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(super) enum Baseline {
    Unbound,
    Signed(ProofReference),
}

impl Baseline {
    pub(super) fn read(root: &Path) -> Result<Self> {
        let Some(bytes) = durable::read_private_record(&root.join(ACTIVE))? else {
            return Ok(Self::Unbound);
        };
        let reference: ProofReference =
            serde_json::from_slice(&bytes).context("invalid installed FHS proof reference")?;
        reference.validate()?;
        Ok(Self::Signed(reference))
    }

    pub(super) fn publish(&self, root: &Path) -> Result<()> {
        let path = root.join(ACTIVE);
        match self {
            Self::Signed(reference) => {
                durable::write_record(&path, &serde_json::to_vec(reference)?)
            }
            Self::Unbound => durable::remove(&path),
        }
    }

    /// Keep the trust source independent of the locator, journal and proof.
    /// The caller must also compare every managed file with this selection.
    pub(super) fn selection(&self, root: &Path, args: &ReleaseArgs) -> Result<Option<Selection>> {
        let Self::Signed(reference) = self else {
            return Ok(None);
        };
        let (_, selection) = authenticate(root, reference, &args.keyring_path()?)?;
        Ok(Some(selection))
    }
}

pub(super) fn authenticate(
    root: &Path,
    reference: &ProofReference,
    keyring: &Path,
) -> Result<(cid::Cid, Selection)> {
    let home = root.parent().context("installation HOME")?;
    let proof = durable::release_proof(home, reference).context("read retained FHS proof")?;
    let trust = IndependentTrustSource::from_path(keyring)?;
    let keys = TrustedKeys::from_bytes(trust.keyring())?;
    let release = proof
        .authenticate(&keys)
        .context("authenticate retained FHS proof")?;
    Ok((
        release.descriptor_cid(),
        release.select(upgrade_cmd::platform()?, COMPATIBILITY_PROFILE)?,
    ))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Transition {
    pub before: Baseline,
    pub after: ProofReference,
}

impl Transition {
    pub(super) fn validate(&self, root: &Path, release: &str) -> Result<()> {
        self.after.validate()?;
        ensure!(
            self.after.root == release,
            "FHS proof differs from journal release"
        );
        if let Baseline::Signed(before) = &self.before {
            before.validate()?;
        }
        let current = Baseline::read(root)?;
        ensure!(
            current == self.before || current == Baseline::Signed(self.after.clone()),
            "installed FHS proof changed outside the recorded transaction"
        );
        Ok(())
    }
}
