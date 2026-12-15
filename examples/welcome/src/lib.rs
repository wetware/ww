use std::io::Write;
use system::{system_capnp::membrane, Guest};

struct Welcome;

fn banner(peer: &str, terminal: bool, no_color: bool) -> String {
    let (marker, check) = if terminal {
        ("⚗️  ", "✓  ")
    } else {
        ("", "")
    };
    let (bold, muted, cyan, green, reset) = if terminal && !no_color {
        ("\x1b[1m", "\x1b[90m", "\x1b[36m", "\x1b[32m", "\x1b[0m")
    } else {
        ("", "", "", "", "")
    };
    format!(
        "\n{bold}{marker}Welcome to Wetware{reset}\n\
         {muted}────────────────────────────────────────────────────────────────────{reset}\n\
         {muted}Host Peer ID{reset}  {cyan}{peer}{reset}\n\
         {muted}Cell{reset}          welcome\n\
         {muted}Component{reset}     WASM · WASI Preview 3\n\n\
         {green}{check}Your first command Cell ran successfully.{reset}\n\n\
         {muted}Website{reset}  https://wetware.run\n\
         {muted}Docs{reset}     https://docs.wetware.run\n\
         {muted}Issues{reset}   https://github.com/wetware/ww/issues\n\n"
    )
}

impl Guest for Welcome {
    async fn run() -> Result<(), ()> {
        let mut args = std::env::args().skip(1);
        // Keep accepting the original flag. Redirected output is always plain.
        match (args.next(), args.next()) {
            (None, None) => {}
            (Some(flag), None) if flag == "--color" => {}
            _ => return Err(eprintln!("usage: welcome [--color]")),
        }
        let terminal = std::env::var("WW_STDOUT_TTY").as_deref() == Ok("1");
        let no_color = std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty());
        system::run(|membrane: membrane::Client| async move {
            let response = membrane.graft_request().send().promise.await?;
            let peer = response.get()?.get_peer_id()?;
            if peer.is_empty() {
                return Err(capnp::Error::failed("missing Host Peer ID".into()));
            }
            let peer = bs58::encode(peer).into_string();
            let mut out = std::io::stdout().lock();
            out.write_all(banner(&peer, terminal, no_color).as_bytes())?;
            out.flush()?;
            Ok(())
        })
        .await
        .map_err(|error| eprintln!("welcome: {error}"))
    }
}

system::export!(Welcome);
