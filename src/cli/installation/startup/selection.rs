//! A deployment owns the association between its capture and its watch.
//! Policy supplies the approved descriptor and principal before any lookup.
use super::Provenance;
use anyhow::{ensure, Context, Result};
use authority::{Epoch, EpochGuard};
use cid::Cid;
use ed25519_dalek::VerifyingKey;
use std::fmt;
use std::future::Future;
use tokio::sync::watch;
use ww::cell::{
    image::{read_verified_path_bounded, select_executable, ExecutableSelection},
    sched::MAX_COMPONENT_BYTES,
};

/// A signed image path absent from the installed capture.
#[derive(Debug)]
pub(crate) struct MissingImage(&'static str);

impl MissingImage {
    #[cfg(test)]
    pub(crate) fn new(path: &'static str) -> Self {
        Self(path)
    }

    pub(crate) fn path(&self) -> &'static str {
        self.0
    }
}

impl fmt::Display for MissingImage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "missing signed image {}", self.0)
    }
}

impl std::error::Error for MissingImage {}

pub(crate) struct Installed {
    capture: Provenance,
    deployment: watch::Receiver<Epoch>,
    client: ipfs::HttpClient,
}

impl Installed {
    pub(crate) fn new(
        capture: Provenance,
        deployment: watch::Receiver<Epoch>,
        client: ipfs::HttpClient,
    ) -> Self {
        Self {
            capture,
            deployment,
            client,
        }
    }

    pub(crate) fn descriptor(&self) -> Cid {
        self.capture.descriptor
    }

    pub(crate) fn image(&self, path: &str) -> Option<Cid> {
        self.capture.images.get(path).copied()
    }

    pub(crate) fn pin(&self, path: &'static str) -> Result<(Cid, usize)> {
        let file = self
            .capture
            .signed
            .artifacts()
            .find(|f| f.path.strip_prefix("fhs/") == Some(path))
            .ok_or(MissingImage(path))?;
        Ok((
            self.image(path).context("invalid image size")?,
            file.size.try_into()?,
        ))
    }

    pub(crate) fn signed_hash(&self, path: &str) -> Option<[u8; 32]> {
        self.capture
            .signed
            .artifacts()
            .find(|f| f.path.strip_prefix("fhs/") == Some(path))
            .map(|f| f.sha256)
    }

    pub(crate) fn contains_image(&self, cid: Cid) -> bool {
        self.capture.images.values().any(|id| *id == cid)
    }

    pub(crate) fn trace(&self) {
        self.capture.trace();
    }

    /// Resolve the ordinary standard-library directory in the effective FHS.
    /// An absent directory is an older generation without bundled sources.
    pub(crate) async fn standard_library_directory(
        &self,
        generation: &Generation,
    ) -> Result<Option<Cid>> {
        let components = ["lib".to_owned(), "glia".to_owned(), "stdlib".to_owned()];
        let selection = generation
            .until_retired(async {
                select_executable(&self.client, generation.root, &components).await
            })
            .await?;
        match selection {
            ExecutableSelection::Directory(cid) => Ok(Some(cid)),
            ExecutableSelection::Missing => Ok(None),
            ExecutableSelection::File { .. } => {
                anyhow::bail!("standard library path is not a directory")
            }
        }
    }
}

/// Construct only in the trusted authorization handler. Paths are fixed by
/// the application. Neither the login client nor an image supplies them.
pub(crate) struct Approval<'a, const N: usize> {
    pub(crate) guard: &'a EpochGuard,
    pub(crate) root: Cid,
    pub(crate) descriptor: Cid,
    pub(crate) recipient: VerifyingKey,
    pub(crate) paths: [&'static str; N],
}

pub(crate) struct Selected<const N: usize> {
    pub(crate) generation: Generation,
    pub(crate) images: [Vec<u8>; N],
}

#[derive(Clone)]
pub(crate) struct Generation {
    guard: EpochGuard,
    root: Cid,
}

impl Generation {
    #[cfg(test)]
    pub(crate) fn for_test(guard: EpochGuard, root: Cid) -> Self {
        Self { guard, root }
    }

    pub(crate) fn matches(&self, guard: &EpochGuard) -> bool {
        self.guard.issued_seq == guard.issued_seq
            && self.guard.receiver.same_channel(&guard.receiver)
            && self.live().is_ok()
    }

    pub(crate) fn live(&self) -> Result<watch::Ref<'_, Epoch>> {
        let current = self.guard.receiver.borrow();
        ensure!(
            !self
                .guard
                .receiver
                .has_changed()
                .context("deployment closed")?
                && current.seq == self.guard.issued_seq
                && current.root == Some(self.root),
            "installed image generation retired"
        );
        Ok(current)
    }

    pub(crate) async fn until_retired<T>(
        &self,
        work: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        self.live()?;
        let mut rx = self.guard.receiver.clone();
        let value = tokio::select! {
            biased;
            _ = rx.changed() => anyhow::bail!("installed image generation retired"),
            value = work => value,
        };
        self.live()?;
        value
    }
}

impl Installed {
    pub(crate) async fn select<const N: usize>(
        &self,
        approval: Approval<'_, N>,
        verified: &VerifyingKey,
    ) -> Result<Selected<N>> {
        self.select_with(approval, verified, async |root, path, limit| {
            read_verified_path_bounded(&self.client, root, path, limit).await
        })
        .await
    }

    async fn select_with<const N: usize>(
        &self,
        approval: Approval<'_, N>,
        verified: &VerifyingKey,
        read: impl AsyncFn(Cid, &'static str, usize) -> Result<Vec<u8>>,
    ) -> Result<Selected<N>> {
        ensure!(
            approval.recipient == *verified
                && approval.descriptor == self.capture.descriptor
                && self.deployment.same_channel(&approval.guard.receiver),
            "installed image grant denied"
        );
        let mut guard = approval.guard.clone();
        // PID0's receiver may predate initial rooting. Mark that version
        // seen once, never resample it across reads or subsequent launches.
        let root = guard
            .receiver
            .borrow_and_update()
            .root
            .context("unrooted deployment")?;
        ensure!(root == approval.root, "unapproved effective root");
        let generation = Generation { guard, root };
        generation.live()?;
        let mut files = Vec::with_capacity(N);
        for (i, path) in approval.paths.iter().copied().enumerate() {
            ensure!(!approval.paths[..i].contains(&path), "duplicate image role");
            let file = self
                .capture
                .signed
                .artifacts()
                .find(|f| f.path.strip_prefix("fhs/") == Some(path))
                .ok_or(MissingImage(path))?;
            ensure!(
                (1..=MAX_COMPONENT_BYTES as u64).contains(&file.size),
                "invalid image size {path}"
            );
            files.push((path, file));
        }
        let mut images = std::array::from_fn(|_| Vec::new());
        for ((path, file), slot) in files.into_iter().zip(&mut images) {
            let bytes = generation
                .until_retired(read(root, path, file.size as usize))
                .await?;
            file.verify(&bytes)?;
            *slot = bytes;
        }
        generation.live()?;
        Ok(Selected { generation, images })
    }
}

#[cfg(test)]
impl Installed {
    pub(crate) fn fixture(
        deployment: watch::Receiver<Epoch>,
        client: ipfs::HttpClient,
        images: &[(&str, &[u8])],
    ) -> Self {
        use sha2::{Digest, Sha256};
        use ww::release::descriptor::{Artifact, DeploymentArtifact};
        let identity = cell::routing_key::derive;
        Self::new(
            Provenance {
                descriptor: identity(b"fixture descriptor"),
                captured: identity(b"fixture capture"),
                signed: DeploymentArtifact {
                    root: identity(b"fixture release"),
                    schema: 2,
                    files: images
                        .iter()
                        .map(|(path, bytes)| Artifact {
                            path: format!("fhs/{path}"),
                            size: bytes.len() as u64,
                            root: identity(bytes),
                            sha256: Sha256::digest(bytes).into(),
                        })
                        .collect(),
                    compatibility: String::new(),
                },
                images: images
                    .iter()
                    .map(|(p, b)| (p.to_string(), identity(b)))
                    .collect(),
            },
            deployment,
            client,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;
    use sha2::{Digest, Sha256};
    use ww::release::descriptor::{Artifact, DeploymentArtifact};

    fn image(bytes: &[u8]) -> Cid {
        cell::routing_key::derive(bytes)
    }

    #[tokio::test]
    async fn policy_and_generation_precede_lookup_and_survive_every_read() -> Result<()> {
        let paths = ["bin/one", "bin/two"];
        let root = image(b"effective");
        let descriptor = image(b"descriptor");
        let epoch = Epoch {
            seq: 7,
            root: Some(root),
            head: vec![],
        };
        let (tx, rx) = watch::channel(epoch.clone());
        let guard = EpochGuard {
            issued_seq: 7,
            receiver: rx.clone(),
        };
        let recipient = SigningKey::from_bytes(&[1; 32]).verifying_key();
        let other = SigningKey::from_bytes(&[2; 32]).verifying_key();
        let approval = || Approval {
            guard: &guard,
            root,
            descriptor,
            recipient,
            paths,
        };
        let files = paths.map(|p| Artifact {
            path: format!("fhs/{p}"),
            size: p.len() as u64,
            root: image(p.as_bytes()),
            sha256: Sha256::digest(p.as_bytes()).into(),
        });
        let capture = Provenance {
            images: Default::default(),
            descriptor,
            captured: image(b"capture"),
            signed: DeploymentArtifact {
                root: image(b"release"),
                schema: 2,
                files: files.to_vec(),
                compatibility: String::new(),
            },
        };
        let installed = Installed::new(
            capture,
            rx,
            ipfs::HttpClient::new("http://127.0.0.1:0".into()),
        );
        let forbidden = async |_, _: &'static str, _| -> Result<Vec<u8>> {
            panic!("denial must precede lookup")
        };
        let (_other_tx, other_rx) = watch::channel(epoch.clone());
        let replacement = EpochGuard {
            issued_seq: 7,
            receiver: other_rx,
        };
        for denied in [
            Approval {
                guard: &replacement,
                ..approval()
            },
            Approval {
                descriptor: root,
                ..approval()
            },
            Approval {
                root: descriptor,
                ..approval()
            },
            Approval {
                paths: ["bin/one", "bin/missing"],
                ..approval()
            },
            Approval {
                paths: ["bin/one", "bin/one"],
                ..approval()
            },
        ] {
            assert!(installed
                .select_with(denied, &recipient, forbidden)
                .await
                .is_err());
        }
        // A missing signed image is a typed, bounded absence that the issuance
        // policy can classify without parsing display text.
        let Err(missing) = installed
            .select_with(
                Approval {
                    paths: ["bin/one", "bin/missing"],
                    ..approval()
                },
                &recipient,
                forbidden,
            )
            .await
        else {
            panic!("missing image must fail selection");
        };
        let typed = missing
            .chain()
            .find_map(|cause| cause.downcast_ref::<MissingImage>())
            .expect("missing image is typed");
        assert_eq!(typed.path(), "bin/missing");
        assert_eq!(typed.to_string(), "missing signed image bin/missing");
        assert!(installed
            .select_with(approval(), &other, forbidden)
            .await
            .is_err());
        assert!(installed.select(approval(), &other).await.is_err());
        let read = async |cid, path: &'static str, limit| {
            assert_eq!(cid, root);
            assert_eq!(limit, path.len());
            Ok(path.as_bytes().to_vec())
        };
        let selected = installed.select_with(approval(), &recipient, read).await?;
        assert_eq!(selected.images, paths.map(|p| p.as_bytes().to_vec()));
        let substitute = async |cid, path: &'static str, limit| {
            let mut bytes = read(cid, path, limit).await?;
            if path == "bin/two" {
                bytes[0] ^= 1;
            }
            Ok(bytes)
        };
        assert!(installed
            .select_with(approval(), &recipient, substitute)
            .await
            .is_err());
        selected.generation.live()?;
        // Never unblock the provider. Watch retirement alone must end selection.
        let (sent, started) = tokio::sync::oneshot::channel();
        let sent = std::cell::RefCell::new(Some(sent));
        let blocked = async |_, _: &'static str, _| {
            sent.borrow_mut().take().unwrap().send(()).unwrap();
            std::future::pending().await
        };
        let (result, ()) = tokio::join!(
            installed.select_with(approval(), &recipient, blocked),
            async {
                started.await.unwrap();
                tx.send_replace(Epoch {
                    seq: 8,
                    ..epoch.clone()
                });
            }
        );
        assert!(result.is_err());
        assert!(selected.generation.live().is_err());
        assert!(installed
            .select_with(approval(), &recipient, forbidden)
            .await
            .is_err());
        tx.send_replace(Epoch::zero());
        assert!(installed
            .select_with(approval(), &recipient, forbidden)
            .await
            .is_err());
        tx.send_replace(epoch.clone());
        assert!(selected.generation.live().is_err());
        let retire_on_last_read = async |cid, path: &'static str, limit| {
            if path == "bin/two" {
                drop(tx.send_replace(Epoch {
                    seq: 9,
                    ..epoch.clone()
                }));
            }
            read(cid, path, limit).await
        };
        assert!(installed
            .select_with(approval(), &recipient, retire_on_last_read)
            .await
            .is_err());
        tx.send_replace(epoch);
        drop(tx);
        assert!(installed
            .select_with(approval(), &recipient, forbidden)
            .await
            .is_err());
        Ok(())
    }
}
