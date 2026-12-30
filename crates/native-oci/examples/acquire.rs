//! Local qualification harness. Host owns CLI syntax and endpoint configuration.
use anyhow::{ensure, Context, Result};
use native_oci::{verify_cached, Registry};
use std::{env, path::PathBuf, time::Instant};

fn main() -> Result<()> {
    let mut args = env::args().skip(1);
    let path = PathBuf::from(args.next().context("missing layout path")?);
    let reference = args.next().context("missing reference")?;
    let platform = args.next().context("missing platform")?;
    let mode = args.next().context("expected online or offline")?;
    let start = Instant::now();
    let report = match mode.as_str() {
        "online" => {
            let mut registry = Registry::new()?;
            if let Some(origin) = args.next() {
                let authority = reference.split_once('/').context("missing authority")?.0;
                registry = registry.with_endpoint(authority, &origin)?;
            }
            ensure!(args.next().is_none(), "unexpected arguments");
            serde_json::to_value(registry.pull(&path, &reference, &platform)?)?
        }
        "offline" => {
            ensure!(args.next().is_none(), "unexpected arguments");
            serde_json::to_value(verify_cached(&path, &reference, &platform)?)?
        }
        _ => anyhow::bail!("expected online or offline"),
    };
    println!(
        "{}",
        serde_json::json!({"elapsed_ms":start.elapsed().as_millis(),"report":report})
    );
    Ok(())
}
