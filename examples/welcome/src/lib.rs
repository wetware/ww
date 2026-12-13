use std::io::Write;
use system::{system_capnp::membrane, Guest};

struct Welcome;

fn banner(peer: &str, color: bool) -> String {
    let (bold, muted, cyan, green, reset) = if color {
        ("\x1b[1m", "\x1b[90m", "\x1b[36m", "\x1b[32m", "\x1b[0m")
    } else {
        ("", "", "", "", "")
    };
    format!(
        "\n{green}◈{reset}  {bold}Welcome to Wetware{reset}\n\
         {muted}────────────────────────────────────────────────────────────────────{reset}\n\
         {muted}Host Peer ID{reset}  {cyan}{peer}{reset}\n\
         {muted}Cell{reset}          welcome\n\
         {muted}Component{reset}     WASM · WASI Preview 3\n\n\
         {green}✓  Your first command Cell ran successfully.{reset}\n\n"
    )
}

impl Guest for Welcome {
    async fn run() -> Result<(), ()> {
        let mut args = std::env::args().skip(1);
        let color = match (args.next(), args.next()) {
            (None, None) => false,
            (Some(flag), None) if flag == "--color" => true,
            _ => return Err(eprintln!("usage: welcome [--color]")),
        };
        system::run(|membrane: membrane::Client| async move {
            let response = membrane.graft_request().send().promise.await?;
            let peer = response.get()?.get_peer_id()?;
            if peer.is_empty() {
                return Err(capnp::Error::failed("missing Host Peer ID".into()));
            }
            let peer = bs58::encode(peer).into_string();
            let mut out = std::io::stdout().lock();
            out.write_all(banner(&peer, color).as_bytes())?;
            out.flush()?;
            Ok(())
        })
        .await
        .map_err(|error| eprintln!("welcome: {error}"))
    }
}

system::export!(Welcome);
