use std::io::Write;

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
        let mut stdout = std::io::stdout().lock();
        stdout
            .write_all(b"remote worker\x00\xff\n")
            .map_err(|_| ())?;
        stdout.flush().map_err(|_| ())?;
        std::process::exit(37);
    }
}

bindings::export!(Worker with_types_in bindings);
