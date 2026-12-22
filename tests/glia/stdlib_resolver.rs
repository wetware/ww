//! Test-only resolver over already verified fixture bytes.
use super::{Snapshot, SnapshotIdentity, PROFILE};
use std::cell::Cell;

pub(super) const MAX_INDEX_BYTES: u64 = 4 * 1024;
pub(super) const MAX_MODULES: usize = 8;
pub(super) const MAX_NAME_BYTES: usize = 64;
pub(super) const MAX_PATH_BYTES: usize = 128;
pub(super) const MAX_SOURCE_BYTES: u64 = 1024;
pub(super) const MAX_SNAPSHOT_BYTES: u64 = 4 * 1024;
const MAX_LIVE_SNAPSHOTS: usize = 2;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Usage {
    pub(super) snapshots: usize,
    pub(super) source_bytes: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum AdmissionError {
    UnsupportedProfile,
    SnapshotLimit,
    LiveLimit,
}

#[derive(Debug, Default)]
pub(super) struct Budget(Cell<Usage>);

impl Budget {
    pub(super) fn usage(&self) -> Usage {
        self.0.get()
    }

    pub(super) fn open(
        &self,
        snapshot: Snapshot,
        profile: &str,
    ) -> Result<Resolver<'_>, AdmissionError> {
        if profile != PROFILE || profile != snapshot.identity.profile {
            return Err(AdmissionError::UnsupportedProfile);
        }
        if snapshot.modules.len() > MAX_MODULES {
            return Err(AdmissionError::SnapshotLimit);
        }
        let mut bytes = 0;
        for (name, source) in &snapshot.modules {
            let size = source.bytes.len() as u64;
            if name.len() > MAX_NAME_BYTES
                || source.path.len() > MAX_PATH_BYTES
                || size > MAX_SOURCE_BYTES
            {
                return Err(AdmissionError::SnapshotLimit);
            }
            bytes += size;
        }
        if bytes > MAX_SNAPSHOT_BYTES {
            return Err(AdmissionError::SnapshotLimit);
        }

        let usage = self.usage();
        // Two admitted snapshots of at most 4 KiB bound retained sources to 8 KiB.
        if usage.snapshots == MAX_LIVE_SNAPSHOTS {
            return Err(AdmissionError::LiveLimit);
        }
        self.0.set(Usage {
            snapshots: usage.snapshots + 1,
            source_bytes: usage.source_bytes + bytes,
        });
        Ok(Resolver {
            snapshot,
            budget: self,
            bytes,
        })
    }
}

/// A consumer can inspect identity and borrow named bytes. The handle owns the
/// snapshot and returns its storage charge on drop.
pub(super) struct Resolver<'a> {
    snapshot: Snapshot,
    budget: &'a Budget,
    bytes: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum LookupError {
    NameLimit,
    MissingModule,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Evidence<'a> {
    pub(super) identity: &'a SnapshotIdentity,
    pub(super) name: &'a str,
    pub(super) signed_path: &'a str,
    pub(super) digest: [u8; 32],
    pub(super) bytes: &'a [u8],
}

impl Resolver<'_> {
    pub(super) fn identity(&self) -> &SnapshotIdentity {
        &self.snapshot.identity
    }

    pub(super) fn lookup(&self, name: &str) -> (Result<Evidence<'_>, LookupError>, usize) {
        if name.len() > MAX_NAME_BYTES {
            return (Err(LookupError::NameLimit), 0);
        }
        for (index, (stored_name, source)) in self.snapshot.modules.iter().enumerate() {
            if stored_name == name {
                return (
                    Ok(Evidence {
                        identity: self.identity(),
                        name: stored_name,
                        signed_path: &source.path,
                        digest: source.digest,
                        bytes: &source.bytes,
                    }),
                    index + 1,
                );
            }
        }
        (Err(LookupError::MissingModule), self.snapshot.modules.len())
    }
}

impl Drop for Resolver<'_> {
    fn drop(&mut self) {
        let usage = self.budget.usage();
        self.budget.0.set(Usage {
            snapshots: usage.snapshots - 1,
            source_bytes: usage.source_bytes - self.bytes,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::super::{file, Source};
    use super::*;

    fn snapshot(bytes_per_module: usize) -> Snapshot {
        let artifact = file("test.glia", b"fixture");
        Snapshot {
            identity: SnapshotIdentity {
                root: artifact.root,
                descriptor: artifact.root,
                inventory: artifact.root,
                profile: PROFILE,
            },
            modules: (0..MAX_MODULES)
                .map(|index| {
                    (
                        format!("Module{index}"),
                        Source {
                            path: format!("module{index}.glia"),
                            digest: artifact.sha256,
                            bytes: vec![0; bytes_per_module].into_boxed_slice(),
                        },
                    )
                })
                .collect(),
        }
    }

    #[test]
    fn budgets_bound_admission_and_lookup() {
        let budget = Budget::default();
        let limit = MAX_SNAPSHOT_BYTES as usize / MAX_MODULES;
        let oversized = snapshot(limit + 1);
        assert_eq!(
            budget.open(oversized, PROFILE).err(),
            Some(AdmissionError::SnapshotLimit)
        );
        assert_eq!(
            budget.open(snapshot(limit), "unsupported").err(),
            Some(AdmissionError::UnsupportedProfile)
        );
        assert_eq!(budget.usage(), Usage::default());

        let first = budget.open(snapshot(limit), PROFILE).unwrap();
        let second = budget.open(snapshot(limit), PROFILE).unwrap();
        let full = Usage {
            snapshots: 2,
            source_bytes: 2 * MAX_SNAPSHOT_BYTES,
        };
        assert_eq!(budget.usage(), full);
        assert_eq!(
            budget.open(snapshot(limit), PROFILE).err(),
            Some(AdmissionError::LiveLimit)
        );
        let last_name = format!("Module{}", MAX_MODULES - 1);
        let (source, comparisons) = first.lookup(&last_name);
        assert_eq!(source.unwrap().bytes.len(), limit);
        assert_eq!(comparisons, MAX_MODULES);
        assert_eq!(
            second.lookup(&"x".repeat(MAX_NAME_BYTES)),
            (Err(LookupError::MissingModule), MAX_MODULES)
        );
        assert_eq!(
            second.lookup(&"x".repeat(MAX_NAME_BYTES + 1)),
            (Err(LookupError::NameLimit), 0)
        );
        assert_eq!(budget.usage(), full);
        drop(first);
        let replacement = budget.open(snapshot(limit), PROFILE).unwrap();
        assert_eq!(budget.usage(), full);
        drop(second);
        drop(replacement);
        assert_eq!(budget.usage(), Usage::default());
    }
}
