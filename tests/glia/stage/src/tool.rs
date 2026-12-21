use super::*;

pub async fn run(grants: membrane::Client, mode: String) -> capnp::Result<()> {
    match mode.as_str() {
        "cancel" => {
            // The driver cancels only once this request reaches its server.
            grants.graft_request().send().promise.await?;
            return Err(failed("unexpected gate release"));
        }
        "early" => return write(b"partial".to_vec(), false).await,
        "reject" => {
            write(b"partial".to_vec(), false).await?;
            write(b"rejected before reading stdin\n".to_vec(), true).await?;
            return Err(failed("invalid input"));
        }
        "fail" | "pressure" => {
            let mut diagnostic = b"fixture diagnostic\n".to_vec();
            diagnostic.resize(256 * 1024, b'!');
            write(diagnostic, true).await?;
        }
        "overflow" | "stderr-overflow" => {
            return write(vec![b'!'; 8 * 1024 * 1024 + 1], mode == "stderr-overflow").await;
        }
        "probe" => {
            restricted(&grants, 0).await?;
            restricted(&grants, 0).await?;
            let input = glia_stdio::read_input().await?;
            if input == b"reject probe" {
                write(vec![b'!'; 256 * 1024], true).await?;
                return Err(failed("probe rejected"));
            }
            return write(input, false).await;
        }
        "copy" => {}
        _ => return Err(failed("unknown mode")),
    }

    let (mut input, done) = stdio::wasi::cli::stdin::read_via_stream();
    loop {
        let (status, chunk) = input.read(Vec::with_capacity(16 * 1024)).await;
        if !chunk.is_empty() {
            write(chunk, false).await?;
        }
        match status {
            StreamResult::Complete(_) => {}
            StreamResult::Dropped => break,
            StreamResult::Cancelled => return Err(failed("stdin cancelled")),
        }
    }
    drop(input);
    done.await.map_err(|_| failed("stdin completion"))?;
    if mode == "fail" {
        return Err(failed("rejected after copy"));
    }
    Ok(())
}
