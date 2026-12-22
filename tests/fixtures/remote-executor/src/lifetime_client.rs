use std::io::Write;

use system::system_capnp::{byte_stream, executor, process};

use super::{failed, spawn_worker};

async fn read(stdout: &byte_stream::Client, expected: &[u8]) -> capnp::Result<()> {
    let mut offset = 0;
    loop {
        let mut read = stdout.read_request();
        read.get()
            .set_max_bytes((expected.len() - offset).max(1) as u32);
        let chunk = read.send().promise.await?;
        let bytes = chunk.get()?.get_data()?;
        let end = offset + bytes.len();
        if expected.get(offset..end) != Some(bytes) || (bytes.is_empty() && offset < expected.len())
        {
            return Err(failed(format!(
                "unexpected lifetime worker stdout at {offset}: {bytes:?}"
            )));
        }
        if end == expected.len() {
            return Ok(());
        }
        offset = end;
    }
}

async fn start(worker: &executor::Client) -> capnp::Result<(process::Client, byte_stream::Client)> {
    let child = spawn_worker(worker).await?;
    let stdout = child
        .stdout_request()
        .send()
        .promise
        .await?
        .get()?
        .get_stream()?;
    read(&stdout, b"started\n").await?;
    Ok((child, stdout))
}

async fn write(child: &process::Client, command: u8) -> capnp::Result<()> {
    let stdin = child
        .stdin_request()
        .send()
        .promise
        .await?
        .get()?
        .get_stream()?;
    let mut write = stdin.write_request();
    write.get().set_data(&[command]);
    write.send().promise.await?;
    Ok(())
}

pub(super) async fn run(worker: &executor::Client) -> capnp::Result<()> {
    let (owner, stdout) = start(worker).await?;
    write(&owner, b'?').await?;
    read(&stdout, b"alive\n").await?;
    write(&owner, b'!').await?;
    let completion = owner.wait_request().send().promise.await?;
    let code = completion.get()?.get_exit_code();
    if code != 0 {
        return Err(failed(format!(
            "retained Process exited {code}, expected 0"
        )));
    }
    drop((completion, stdout, owner));

    let (first, stdout) = start(worker).await?;
    let last = first.clone();
    drop(first);
    // The following stream round trip occurs on the same connection after
    // wait is dispatched. The wait observes cleanup without owning Process.
    let completion = last.wait_request().send().promise;
    write(&last, b'?').await?;
    read(&stdout, b"alive\n").await?;
    drop((stdout, last));
    let code = completion.await?.get()?.get_exit_code();
    if code != 137 {
        return Err(failed(format!(
            "shared Process exited {code}, expected 137"
        )));
    }

    let (owner, stdout) = start(worker).await?;
    drop(owner);
    // This stream is the only worker reference left on B. EOF shows the
    // writer closed. The independent Host A observer verifies backend cleanup.
    read(&stdout, b"").await?;
    drop(stdout);
    println!("retained Process: alive, exit 0; shared Process: alive after one release, exit 137 after final release; stream only: EOF after final release");
    Ok(())
}

pub(super) async fn await_disconnect(worker: &executor::Client) -> capnp::Result<()> {
    let (owner, stdout) = start(worker).await?;
    drop(stdout);
    println!("disconnect ready");
    std::io::stdout().flush()?;
    // Host B is killed with the owner live and no worker request outstanding.
    std::future::pending::<()>().await;
    drop(owner);
    Ok(())
}
