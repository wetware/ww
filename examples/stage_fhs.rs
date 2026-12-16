//! Build-time packaging helper; this is not a runtime kernel selector.

use std::path::PathBuf;

use anyhow::{bail, Result};
use ww::packaging::{stage_fhs, verify_inventory};

fn main() -> Result<()> {
    let arguments: Vec<_> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    match arguments.as_slice() {
        [op, sources, inventory, root] if op.to_str() == Some("stage") => {
            stage_fhs(sources, inventory, root)
        }
        [op, inventory, root] if op.to_str() == Some("verify") => {
            verify_inventory(inventory, root).map(|_| ())
        }
        _ => bail!("usage: stage_fhs (stage SOURCES.json | verify) INVENTORY.json FHS_DIRECTORY"),
    }
}
