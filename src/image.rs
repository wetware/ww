//! Authority-neutral image preparation shared by deployment and `image check`.
//!
//! Callers retain all source roots before preparation. Composition imports and
//! recursively pins the effective root; a successful return acknowledges that
//! pin, not exclusive ownership. Neither function creates deployment authority,
//! a guest instance, a readiness gate, or runtime services.

use std::future::Future;
use std::time::Duration;

use anyhow::{Context, Result};
use cell::engine::RuntimeEngine;
use cell::image::{compose_layers, select_kernel_file, FrozenLayer};
use cid::Cid;
use tokio::sync::watch;

use crate::ipfs::BootClient;
use crate::kernel::{Compilation, PreparedKernel};

pub(crate) const OPERATION_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub(crate) struct OperationTimeout {
    pub(crate) operation: &'static str,
    pub(crate) timeout: Duration,
}

impl std::fmt::Display for OperationTimeout {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "deployment operation {} made no progress within {}s",
            self.operation,
            self.timeout.as_secs_f64()
        )
    }
}

impl std::error::Error for OperationTimeout {}

#[derive(Debug)]
pub(crate) struct PermanentPreparationError(pub(crate) String);

impl std::fmt::Display for PermanentPreparationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for PermanentPreparationError {}

pub(crate) async fn bounded<T>(
    operation: &'static str,
    future: impl Future<Output = Result<T>>,
) -> Result<T> {
    tokio::time::timeout(OPERATION_TIMEOUT, future)
        .await
        .map_err(|_| OperationTimeout {
            operation,
            timeout: OPERATION_TIMEOUT,
        })?
}

/// Admit the selected Stem CID under the same deadline in deployment and preflight.
pub async fn retain_head_image(
    cid: Cid,
    client: &BootClient,
    cancel: &mut watch::Receiver<bool>,
) -> Result<()> {
    bounded(
        "head image admission",
        cell::image::retain_head_image(cid, client, cancel),
    )
    .await
    .with_context(|| format!("admitting authoritative head {cid}"))
}

pub(crate) fn selected_root(
    head: Option<Cid>,
    installed_baseline: Option<&FrozenLayer>,
) -> Result<Cid> {
    let root = match (head, installed_baseline) {
        (Some(root), None) => root,
        (None, Some(root)) => root.cid(),
        _ => {
            return Err(PermanentPreparationError(
                "deployment requires exactly one image root".to_owned(),
            )
            .into())
        }
    };
    cell::image::validate_image_root_cid(root)?;
    Ok(root)
}

/// Compose one retained image root followed by frozen namespace and CLI overlays.
pub async fn compose_root(
    head: Option<Cid>,
    installed_baseline: Option<&FrozenLayer>,
    frozen_mounts: &[FrozenLayer],
    client: &BootClient,
    cancel: &mut watch::Receiver<bool>,
) -> Result<Cid> {
    if *cancel.borrow() {
        anyhow::bail!("deployment preparation cancelled");
    }
    let root = selected_root(head, installed_baseline)?;
    bounded(
        "effective-root merge",
        compose_layers(Some(root), frozen_mounts, client, cancel),
    )
    .await
    .context("composing effective deployment root")
}

/// Select verified `/boot/kernel.wasm` bytes and run production P3 static
/// validation. Deployment can prewarm its filesystem before this step.
///
/// Cancellation releases the async waiter. An admitted native compiler retains
/// its physical slot until Wasmtime returns; no guest code executes.
pub async fn prepare_kernel(
    effective: Cid,
    client: &BootClient,
    runtime: RuntimeEngine,
    compilation: &Compilation,
    cancel: &mut watch::Receiver<bool>,
) -> Result<PreparedKernel> {
    let file = select_kernel_file(effective, client, cancel)
        .await
        .context("selecting /boot/kernel.wasm from effective deployment root")?;
    tokio::select! {
        biased;
        _ = preparation_cancelled(cancel) => anyhow::bail!("deployment preparation cancelled"),
        result = PreparedKernel::prepare(file, compilation, runtime) => result,
    }
}

async fn preparation_cancelled(cancel: &mut watch::Receiver<bool>) {
    loop {
        if *cancel.borrow_and_update() {
            return;
        }
        if cancel.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}
