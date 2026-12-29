//! Bind the shell's private WasmGC storage before component validation.
//! The library has no imports and receives no instances from the shell.
use anyhow::{bail, Context, Result};
use std::{env, fs};
use wit_component::{ComponentEncoder, LibraryInfo};

fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let [shell, heap, output] = args.as_slice() else {
        bail!("usage: glia-shell-compose SHELL_CORE HEAP_CORE COMPONENT");
    };
    let component = ComponentEncoder::default()
        .module(&fs::read(shell).context("read shell core")?)?
        .library(
            "glia-private",
            &fs::read(heap).context("read shell heap")?,
            LibraryInfo { arguments: vec![] },
        )?
        .validate(true)
        .encode()
        .context("compose shell with private heap")?;
    fs::write(output, component).context("write shell component")
}
