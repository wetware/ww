use std::io::{Read, Write};

mod bindings {
    wit_bindgen::generate!({
        path: "../../../std/system/wit",
        world: "sync-command",
        generate_all,
    });
}

struct Worker;

impl bindings::exports::wasi::cli::run::Guest for Worker {
    async fn run() -> Result<(), ()> {
        let mut input = std::io::stdin().lock();
        let mut output = std::io::stdout().lock();
        output.write_all(b"started\n").map_err(|_| ())?;
        output.flush().map_err(|_| ())?;
        loop {
            let mut command = [0];
            input.read_exact(&mut command).map_err(|_| ())?;
            match command[0] {
                b'?' => {
                    output.write_all(b"alive\n").map_err(|_| ())?;
                    output.flush().map_err(|_| ())?;
                }
                b'!' => return Ok(()),
                _ => return Err(()),
            }
        }
    }
}

bindings::export!(Worker with_types_in bindings);
