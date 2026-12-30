//! Offline preparation into a new file under a private directory.
use anyhow::{ensure, Context, Result};
use std::{env, path::Path};

fn main() -> Result<()> {
    let mut args = env::args().skip(1);
    let layout = args.next().context("expected OCI layout")?;
    let reference = args.next().context("expected pinned reference")?;
    let platform = args.next().context("expected platform")?;
    let output = args.next().context("expected new store path")?;
    ensure!(args.next().is_none(), "unexpected argument");
    println!(
        "{}",
        native_oci::prepare_to(
            Path::new(&layout),
            &reference,
            &platform,
            Path::new(&output)
        )?
    );
    Ok(())
}
