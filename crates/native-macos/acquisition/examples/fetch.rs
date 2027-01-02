//! Developer fixture. No configuration discovery, installation or activation.
use anyhow::{bail, Context, Result};
use ipfs::HttpClient;
use release::auth::{TrustedKeys, MAX_MANIFEST_BYTES};
use std::io::Read;
use std::path::Path;
use ww_native_acquisition::{acquire, Approval};

fn small(path: &str, max: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(max as u64 + 1)
        .read_to_end(&mut bytes)?;
    anyhow::ensure!(bytes.len() <= max, "input too large");
    Ok(bytes)
}
fn pin(value: &str) -> Result<[u8; 32]> {
    let mut out = [0; 32];
    hex::decode_to_slice(value, &mut out)?;
    Ok(out)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [cache, keys, manifest, signature, inventory, supervisor, adapter, archive, source @ ..] =
        args.as_slice()
    else {
        bail!("expected CACHE KEYS MANIFEST SIG INVENTORY SUPERVISOR ADAPTER ARCHIVE [URL CID]")
    };
    let approval = Approval {
        keys: &TrustedKeys::from_bytes(&small(keys, 122)?)?,
        manifest: &small(manifest, MAX_MANIFEST_BYTES)?,
        signature: &small(signature, 64)?,
        inventory: pin(inventory)?,
        supervisor: pin(supervisor)?,
        adapter: pin(adapter)?,
        archive: pin(archive)?,
    };
    let client;
    let input = match source {
        [] => None,
        [endpoint, root] => {
            client = HttpClient::new(endpoint.clone());
            Some((&client, root.parse()?))
        }
        _ => bail!("supply both URL and CID or neither"),
    };
    let assets = acquire(Some(&approval), Path::new(cache), input)
        .await?
        .context("no assets")?;
    println!("{assets:?}");
    Ok(())
}
