mod arc;
pub mod bloom;
mod fs_driver;
mod fs_work;
mod pinner;
mod pinset;
mod resources;

pub use arc::{ArcInner, ArcStats};
pub use bloom::AtomicBloom;
pub use fs_driver::{HostFsOwner, HostFsStartError};
pub use fs_work::{
    CleanupPhase, CleanupRegistration, FilesystemOperation, FsCancellation, FsCleanupState,
    FsCompletion, FsDirectoryBuildSnapshot, FsFinalizer, FsOperationBackend, FsOperationReceipt,
    FsOperationWaiter, FsOwner, FsResultEnvelope, FsRootId, FsScope, FsSnapshot, FsSnapshotError,
    FsWorkError, FsWorkToken, FS_DIRECTORY_BUILD_CAPACITY,
};
#[cfg(feature = "test-support")]
pub use fs_work::{FsTestEvent, FsTestStage};
pub use pinner::{
    DirectoryEntry, DirectoryEntryKind, PathWriteNotOwned, PathWriteScope, PathWriteSourcePanic,
    Pinner,
};
pub use pinset::{CacheMode, IsolatedPinset, PinsetCache, StagedContent, StagedContentLease};
pub use resources::{
    AdmissionError, AdmissionKind, CellLimits, CellResources, ForegroundProducerPermit,
    ForegroundTransaction, HostLimits, HostResources, LogicalIoPermit, ResourceLimitError,
};

/// Reserved for executable code. This boundary also applies when the
/// current invocation has disabled compilation caching or changed HOME.
pub const PRIVATE_WASMTIME_DIRECTORY: &str = ".ww-wasmtime-v1";

/// Check the descriptor that will supply image bytes, including when a
/// publisher follows a symbolic link. Never close and reopen by name.
pub fn check_image_source(fd: &impl std::os::fd::AsFd) -> anyhow::Result<()> {
    #[cfg(target_os = "linux")]
    let path = {
        use std::os::fd::AsRawFd;
        std::fs::read_link(format!("/proc/self/fd/{}", fd.as_fd().as_raw_fd()))?
    };
    #[cfg(target_os = "macos")]
    let path = {
        use std::os::unix::ffi::OsStringExt;
        std::path::PathBuf::from(std::ffi::OsString::from_vec(
            rustix::fs::getpath(fd)?.into_bytes(),
        ))
    };
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    anyhow::ensure!(
        !path.iter().any(|name| name.eq_ignore_ascii_case(std::ffi::OsStr::new(PRIVATE_WASMTIME_DIRECTORY))),
        "cannot publish private Wasmtime cache"
    );
    Ok(())
}
