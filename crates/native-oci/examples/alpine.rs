//! Produce a local integration fixture. Never resolve a tag or run an image.
use anyhow::{ensure, Context, Result};
use std::{env, fs, path::PathBuf};

const REF: &str = "docker.io/library/alpine@sha256:49340b346798875b5592e5d420241f2f9cfba5f47e62ebb1446a1b34734e898f";

fn main() -> Result<()> {
    let mut args = env::args_os().skip(1).map(PathBuf::from);
    let layout = args.next().context("expected layout")?;
    let output = args.next().context("expected new output directory")?;
    ensure!(
        !output.exists() && args.next().is_none(),
        "expected new output directory"
    );
    let image = native_oci::prepare(&layout, REF, "linux/arm64")?;
    let temp = tempfile::tempdir_in(output.parent().context("expected parent")?)?;
    fs::write(temp.path().join("store.tar"), image.store_tar())?;
    fs::write(
        temp.path().join("descriptor.json"),
        serde_json::to_vec_pretty(image.descriptor())?,
    )?;
    let pin = image.store_digest();
    native_oci::verify_copy(fs::File::open(temp.path().join("store.tar"))?, &pin)?;
    fs::rename(temp.path(), output)?;
    println!("{pin}");
    Ok(())
}
