//! Offline development check. Pins must come from the trusted operator.
use std::path::Path;
use ww_native_macos_assets::{install_linux, install_mac, remove};

fn pin(text: &str) -> Result<[u8; 32], hex::FromHexError> {
    let mut bytes = [0; 32];
    hex::decode_to_slice(text, &mut bytes)?;
    Ok(bytes)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<_> = argv.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["remove", cache, inventory] => remove(Path::new(cache), pin(inventory)?)?,
        ["linux-arm64", fhs, cache, inventory, supervisor, adapter] => {
            let set = install_linux(
                Path::new(fhs),
                Path::new(cache),
                pin(inventory)?,
                pin(supervisor)?,
                pin(adapter)?,
            )?;
            println!("{}", set.supervisor.display());
        }
        ["macos-arm64", fhs, cache, inventory, supervisor, adapter, archive] => {
            let set = install_mac(
                Path::new(fhs),
                Path::new(cache),
                pin(inventory)?,
                pin(supervisor)?,
                pin(adapter)?,
                pin(archive)?,
            )?;
            println!("{}", set.boot.launcher.display());
        }
        #[cfg(all(feature = "host", target_os = "macos", target_arch = "aarch64"))]
        ["doctor", fhs, cache, inventory, supervisor, adapter, archive, store, state, image] => {
            use ww_native_macos_assets::{verify_guest, Guest};
            verify_guest(&Guest {
                fhs: fhs.into(),
                cache: cache.into(),
                inventory: pin(inventory)?,
                supervisor: pin(supervisor)?,
                adapter: pin(adapter)?,
                archive: pin(archive)?,
                store: store.into(),
                state: state.into(),
                image: image.to_string(),
                domain: "a".repeat(64),
                console: Path::new(state).join("unused"),
            })?;
        }
        _ => {
            return Err(concat!(
                "expected PLATFORM FHS CACHE INVENTORY SUPERVISOR ADAPTER [ARCHIVE] ",
                "or doctor ... STORE STATE IMAGE or remove CACHE INVENTORY"
            )
            .into())
        }
    }
    Ok(())
}
