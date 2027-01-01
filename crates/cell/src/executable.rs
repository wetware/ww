//! Checked native readers for the immutable Runtime wire contract.
//! Decoding never fetches content or resolves names.

use crate::{mount, routing_key, sched::MAX_COMPONENT_BYTES};
use anyhow::{bail, ensure, Result};
use authority::system_capnp::{executable, executor, load_outcome, runtime};
use cid::Cid;
use ipfs::cid_identity::decode_cid;

const RAW: u64 = 0x55;
const DAG_PB: u64 = 0x70;

fn locator(value: &[u8]) -> Result<Cid> {
    let cid = decode_cid(value)?;
    ensure!(
        matches!(cid.codec(), RAW | DAG_PB),
        "unsupported executable codec"
    );
    Ok(cid)
}

fn directory(value: &[u8]) -> Result<Cid> {
    let cid = locator(value)?;
    ensure!(cid.codec() == DAG_PB, "expected a UnixFS directory CID");
    Ok(cid)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Executable<'a> {
    Bytecode(&'a [u8]),
    Cid(Cid),
    Unixfs { root: Cid, components: Vec<String> },
}

pub enum LoadOutcome {
    Loaded {
        executor: executor::Client,
        bytecode_cid: Cid,
        source_file: Option<Cid>,
    },
    Missing,
    Directory(Cid),
}

impl<'a> Executable<'a> {
    /// Validate structure and input bounds. Providers must still verify blocks,
    /// enforce retrieval budgets and validate the assembled component.
    pub fn read(input: executable::Reader<'a>) -> Result<Self> {
        Ok(match input.which()? {
            executable::Bytecode(bytes) => {
                let bytes = bytes?;
                ensure!(
                    !bytes.is_empty() && bytes.len() <= MAX_COMPONENT_BYTES,
                    "invalid bytecode length"
                );
                Self::Bytecode(bytes)
            }
            executable::ContainerRoot(_) => bail!("portable OCI root requires Host resolution"),
            executable::Container(_) => bail!("container execution withheld"),
            executable::Cid(value) => Self::Cid(locator(value?)?),
            executable::Unixfs(value) => {
                let value = value?;
                let root = directory(value.get_root()?)?;
                let path = value.get_path()?;
                ensure!(
                    path.len() <= mount::MAX_MOUNT_ARGUMENT_BYTES,
                    "UnixFS path too long"
                );
                let components = mount::canonical_components(path.to_str()?)?;
                Self::Unixfs { root, components }
            }
        })
    }

    /// Check the reply against the original input. Only a verified path miss
    /// permits search to continue. RPC errors never reach this reader.
    pub fn read_outcome(&self, reply: runtime::load_results::Reader<'_>) -> Result<LoadOutcome> {
        match reply.get_outcome()?.which()? {
            load_outcome::Loaded(loaded) => {
                ensure!(
                    !loaded.has_resolved_container(),
                    "unexpected container metadata"
                );
                let executor = reply.get_executor()?;
                let bytecode_cid = decode_cid(loaded.get_executable_cid()?)?;
                ensure!(
                    routing_key::is_canonical(&bytecode_cid),
                    "invalid bytecode identity"
                );
                let source_file = if loaded.has_source_file() {
                    Some(locator(loaded.get_source_file()?)?)
                } else {
                    None
                };
                match (self, source_file) {
                    (Self::Bytecode(bytes), None) => ensure!(
                        routing_key::derive(bytes) == bytecode_cid,
                        "wrong bytecode identity"
                    ),
                    (Self::Cid(expected), Some(actual)) if *expected == actual => {}
                    (Self::Unixfs { .. }, Some(_)) => {}
                    _ => bail!("inconsistent executable source"),
                }
                if let Some(raw) = source_file.filter(routing_key::is_canonical) {
                    ensure!(raw == bytecode_cid, "wrong raw bytecode identity");
                }
                Ok(LoadOutcome::Loaded {
                    executor,
                    bytecode_cid,
                    source_file,
                })
            }
            load_outcome::Missing(())
                if !reply.has_executor() && matches!(self, Self::Unixfs { .. }) =>
            {
                Ok(LoadOutcome::Missing)
            }
            load_outcome::Directory(value) if !reply.has_executor() => {
                let cid = directory(value?)?;
                ensure!(
                    matches!(self, Self::Unixfs { .. }) || *self == Self::Cid(cid),
                    "inconsistent directory"
                );
                Ok(LoadOutcome::Directory(cid))
            }
            _ => bail!("invalid load outcome"),
        }
    }
}

/// Require a successful inline load with the identity of the supplied bytes.
pub fn loaded_bytecode(
    bytes: &[u8],
    reply: runtime::load_results::Reader<'_>,
) -> Result<executor::Client> {
    match Executable::Bytecode(bytes).read_outcome(reply)? {
        LoadOutcome::Loaded { executor, .. } => Ok(executor),
        _ => bail!("expected a loaded bytecode result"),
    }
}
