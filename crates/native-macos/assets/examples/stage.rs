//! Local fixture only. Supply the inventory digest independently of the FHS.
use sha2::{Digest, Sha256};
use std::path::Path;
use ww_native_macos_assets::{materialize, Pin, Pins};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [receipt, digest, fhs, cache] = args.as_slice() else {
        return Err("usage: stage RECEIPT SHA256 FHS CACHE".into());
    };
    let contents = std::fs::read_to_string(receipt)?;
    if hex::encode(Sha256::digest(contents.as_bytes())) != *digest {
        return Err("unapproved inventory".into());
    }
    let mut lines = contents.lines();
    let mut pin = |name| -> Result<Pin, Box<dyn std::error::Error>> {
        let line = lines.next().ok_or("missing pin")?;
        let mut fields = line.split_whitespace();
        if fields.next() != Some(name) {
            return Err("unexpected pin".into());
        }
        let bytes = fields.next().ok_or("missing length")?.parse()?;
        let mut sha256 = [0; 32];
        hex::decode_to_slice(fields.next().ok_or("missing digest")?, &mut sha256)?;
        if fields.next().is_some() {
            return Err("unexpected field".into());
        }
        Ok(Pin { bytes, sha256 })
    };
    let pins = Pins {
        launcher: pin("vzlauncher")?,
        kernel: pin("kernel")?,
        kernel_gzip: pin("kernel.gz")?,
        initramfs: pin("initramfs")?,
        initramfs_gzip: pin("initramfs.gz")?,
    };
    if lines.next().is_some() {
        return Err("unexpected pin".into());
    }
    let assets = materialize(Some(&pins), Path::new(fhs), Path::new(cache))?
        .ok_or("no authorized assets")?;
    println!(
        "{}",
        assets
            .launcher
            .parent()
            .ok_or("no release directory")?
            .display()
    );
    Ok(())
}
