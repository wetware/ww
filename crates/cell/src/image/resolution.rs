//! Freeze mount syntax into retained immutable operations once per invocation.

use std::{fmt, path::Path};

use anyhow::{ensure, Context, Result};
use cid::Cid;
use tokio::sync::watch;

use crate::mount::{classify_source, Mount, MountSource, MAX_MOUNT_OPERATIONS};

use super::{
    await_or_cancel, composer, whiteout, CaptureBatch, CaptureCancellation, CaptureRequest,
    CompositionError, FrozenLayer, FrozenMount,
};

/// Acknowledged identities, not independent pin ownership claims. Every root
/// must enter deployment protection before any preparation starts.
#[derive(Debug)]
pub struct ResolvedMounts {
    pub mounts: Vec<FrozenLayer>,
    pub retained_roots: Vec<Cid>,
}

/// Failure does not unpin acknowledged, shared, or uncertain source roots.
#[derive(Debug)]
pub struct MountResolutionFailure {
    pub retained_roots: Vec<Cid>,
    pub uncertain_publication: bool,
    error: anyhow::Error,
}

impl fmt::Display for MountResolutionFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "mount resolution failed: {:#}; acknowledged source roots remain retained: {:?}",
            self.error, self.retained_roots
        )?;
        if self.uncertain_publication {
            write!(
                f,
                "; publication outcome is uncertain and may have left blocks or pins"
            )?;
        }
        Ok(())
    }
}
impl std::error::Error for MountResolutionFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.error.as_ref())
    }
}

/// Resolve and publish mounts using the ordinary retention order.
/// All local paths must already be absolute invocation-time paths. Local
/// capture completes before publication, and immutable roots are retained
/// before inspection. Cancellation waits for the local capture worker.
/// The owned guard is released after local capture, before network operations.
pub async fn resolve_frozen_mounts_with_cancel(
    mounts: &[Mount],
    client: &ipfs::BootClient,
    transaction: &cache::ForegroundTransaction,
    authoritative_head: bool,
    cancel: &mut watch::Receiver<bool>,
    local_capture_guard: impl Send + 'static,
) -> Result<ResolvedMounts> {
    let (resolved, _) = resolve_frozen_mounts_checked(
        mounts,
        client,
        transaction,
        authoritative_head,
        cancel,
        local_capture_guard,
        |_| Ok(()),
    )
    .await?;
    Ok(resolved)
}

/// Inspect the sealed local sources in local request order on the capture
/// worker, under the same guard. Return the result only after publication
/// and verification of the full batch. No local sources means no check.
pub async fn resolve_frozen_mounts_checked<T: Send + 'static>(
    mounts: &[Mount],
    client: &ipfs::BootClient,
    transaction: &cache::ForegroundTransaction,
    authoritative_head: bool,
    cancel: &mut watch::Receiver<bool>,
    local_capture_guard: impl Send + 'static,
    check: impl FnOnce(&[super::CapturedSource]) -> Result<T> + Send + 'static,
) -> Result<(ResolvedMounts, Option<T>)> {
    ensure!(
        mounts.len() + usize::from(authoritative_head) <= MAX_MOUNT_OPERATIONS,
        "mount operation limit exceeded (including authoritative head)"
    );
    // Complete pure validation before admission, capture, or network work.
    let sources = mounts
        .iter()
        .map(|mount| classify_source(&mount.source))
        .collect::<Result<Vec<_>>>()?;
    let requests = mounts
        .iter()
        .zip(&sources)
        .filter_map(|(mount, source)| matches!(source, MountSource::Local).then_some(mount))
        .map(|mount| {
            ensure!(
                Path::new(&mount.source).is_absolute(),
                "local mount must be frozen against invocation CWD before resolution: {}",
                mount.source
            );
            Ok(CaptureRequest {
                path: mount.source.clone().into(),
                root_mount: mount.is_root(),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let mut retained_roots = Vec::new();
    let mut uncertain_publication = false;
    let result = async {
        ensure!(
            !*cancel.borrow() && cancel.has_changed().is_ok(),
            "mount resolution cancelled"
        );
        let captured = if requests.is_empty() {
            drop(local_capture_guard);
            None
        } else {
            let cancellation = CaptureCancellation::default();
            let capture = CaptureBatch::capture_checked(
                requests,
                transaction,
                cancellation.clone(),
                local_capture_guard,
                check,
            );
            tokio::pin!(capture);
            Some(tokio::select! {
                biased;
                _ = cancel.changed() => {
                    cancellation.cancel();
                    let _ = capture.await;
                    anyhow::bail!("mount resolution cancelled during capture");
                },
                result = &mut capture => result?,
            })
        };
        let mut budget = composer::InspectionBudget::default();
        let (mut local_sources, checked) = match captured {
            Some((batch, checked)) => {
                // On cancellation the publication layer reports uncertainty.
                match batch.publish_with_budget(client, cancel, &mut budget).await {
                    Ok(published) => {
                        let sources = published.into_sources();
                        retained_roots.extend(sources.iter().map(|source| source.cid()));
                        (sources.into_iter(), Some(checked))
                    }
                    Err(error) => {
                        retained_roots.extend(error.acknowledged_roots.iter().copied());
                        uncertain_publication = error.uncertain_source.is_some();
                        return Err(anyhow::Error::new(error));
                    }
                }
            }
            None => (Vec::new().into_iter(), None),
        };
        let mut frozen = Vec::with_capacity(mounts.len());
        for (mount, source) in mounts.iter().zip(sources) {
            let source = match source {
                MountSource::Local => local_sources
                    .next()
                    .context("missing captured mount source")?,
                source => {
                    let (root, components) = match source {
                        MountSource::Immutable { root, components } => (root, components),
                        MountSource::Named { name, components } => {
                            await_or_cancel(
                                cancel,
                                client.select_ipns(&name, |record| {
                                    let path = std::str::from_utf8(record.value())
                                        .context("signed IPNS mount path is not UTF-8")?;
                                    crate::mount::resolved_named_path(path, components)
                                }),
                            )
                            .await?
                        }
                        MountSource::Local => unreachable!(),
                    };
                    let descriptor = root.codec() == whiteout::CODEC;
                    if descriptor {
                        ensure!(
                            components.is_empty() && mount.is_root(),
                            CompositionError::InvalidTarget(
                                "whiteout layers require a whole source at the root target".into()
                            )
                        );
                        validate_whiteout(root, client, cancel, &mut budget).await?;
                    }
                    // Retain the original immutable root before reading any path.
                    uncertain_publication = true;
                    await_or_cancel(cancel, retain_immutable_root(root, client)).await?;
                    retained_roots.push(root);
                    uncertain_publication = false;
                    if descriptor {
                        frozen.push(FrozenLayer::whiteout(root));
                        continue;
                    }
                    let selected = await_or_cancel(
                        cancel,
                        composer::inspect_path(client, root, &components, &mut budget),
                    )
                    .await?;
                    if selected.cid() != root {
                        uncertain_publication = true;
                        await_or_cancel(cancel, client.import_composed(&selected.cid(), &[]))
                            .await
                            .with_context(|| {
                                format!("retaining selected immutable source {}", selected.cid())
                            })?;
                        retained_roots.push(selected.cid());
                        uncertain_publication = false;
                    }
                    selected
                }
            };
            frozen.push(FrozenMount::new(source, mount.target.clone())?.into());
        }
        Ok((frozen, checked))
    }
    .await;
    match result {
        Ok((mounts, checked)) => Ok((
            ResolvedMounts {
                mounts,
                retained_roots,
            },
            checked,
        )),
        Err(error) => Err(MountResolutionFailure {
            retained_roots,
            uncertain_publication,
            error,
        }
        .into()),
    }
}

/// Retain the selected Stem image until composition acknowledges its output.
pub async fn retain_head_image(
    cid: Cid,
    client: &ipfs::BootClient,
    cancel: &mut watch::Receiver<bool>,
) -> Result<()> {
    ensure!(!*cancel.borrow(), "head admission cancelled");
    super::validate_image_root_cid(cid)?;
    // Await the bounded pin attempt so deployment can account for an
    // acknowledgement received after speculative cancellation.
    fetch_and_pin(cid, client).await
}

async fn validate_whiteout(
    cid: Cid,
    client: &ipfs::BootClient,
    cancel: &mut watch::Receiver<bool>,
    budget: &mut composer::InspectionBudget,
) -> Result<()> {
    await_or_cancel(cancel, composer::inspect_whiteout(client, cid, budget))
        .await
        .with_context(|| format!("validating whiteout layer {cid}"))
}

async fn retain_immutable_root(cid: Cid, client: &ipfs::BootClient) -> Result<()> {
    // CAR import pins offline. First fetch and recursively pin via Kubo's
    // network, then require a strict CAR acknowledgement for the exact root.
    fetch_and_pin(cid, client).await?;
    client.import_composed(&cid, &[])
        .await
        .with_context(|| format!(
            "confirming recursive pin for source {cid}; failed acknowledgement may have left blocks or pins"
        ))
}

async fn fetch_and_pin(cid: Cid, client: &ipfs::BootClient) -> Result<()> {
    client.pin_add_once(&cid.to_string())
        .await
        .with_context(|| format!(
            "fetching and retaining source root {cid}; failed acknowledgement may have left blocks or pins"
        ))
}
