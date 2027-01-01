//! Two distinct loss paths with outstanding public calls. Only the test
//! controller can see the supervisor and launcher sockets.
use super::*;
use std::os::{
    fd::{AsFd, OwnedFd},
    unix::process::ExitStatusExt,
};
use tokio::{
    io::AsyncReadExt,
    net::{UnixListener, UnixStream},
    process::{Child, Command},
};

async fn pending_io(
    session: UserSession<'_>,
    ready: impl Future<Output = Result<()>>,
) -> Result<()> {
    let executor = checked_grant(&session, Trial::ALPINE).await?;
    let process = launch(&executor, TREE).await?;
    let out = process
        .stdout_request()
        .send()
        .promise
        .await?
        .get()?
        .get_stream()?;
    let err = process
        .stderr_request()
        .send()
        .promise
        .await?
        .get()?
        .get_stream()?;
    let input = process
        .stdin_request()
        .send()
        .promise
        .await?
        .get()?
        .get_stream()?;
    let read = |s: &byte_stream::Client| {
        let mut req = s.read_request();
        req.get().set_max_bytes(1);
        req.send().promise
    };
    ensure!(read(&out).await?.get()?.get_data()? == b"R");
    let denial = launch(&executor, TREE)
        .await
        .err()
        .context("unexpected second admission")?;
    ensure!(
        denial.to_string().contains("capacity exhausted"),
        "{denial}"
    );
    let mut stdout = read(&out);
    let mut stderr = read(&err);
    let mut write = input.write_request();
    write.get().set_data(&vec![42; 512 * 1024]);
    let mut stdin = write.send().promise;
    let mut wait = process.wait_request().send().promise;
    tokio::select! {
        biased;
        _ = &mut stdout => bail!("stdout completed before caller loss"),
        _ = &mut stderr => bail!("stderr completed before caller loss"),
        _ = &mut stdin => bail!("stdin completed before caller loss"),
        _ = &mut wait => bail!("wait completed before caller loss"),
        _ = tokio::time::sleep(Duration::from_millis(150)) => {}
    }
    // No public wait reply is required for cleanup. Hold the final Process
    // reference across the cut.
    ready.await?;
    let (a, b, c, w) = timeout(Duration::from_secs(3), async {
        tokio::join!(stdout, stderr, stdin, wait)
    })
    .await?;
    for (stream, error) in [
        ("stdout", a.err()),
        ("stderr", b.err()),
        ("stdin", c.err()),
        ("wait", w.err()),
    ] {
        let error = error.context("unexpected live stream")?;
        ensure!(
            error.kind == capnp::ErrorKind::Disconnected,
            "{stream}: {error}"
        );
        eprintln!("after intentional Terminal cut {stream} {:?}", error.kind);
    }
    drop(process);
    Ok(())
}

pub(super) async fn disconnect(
    mut server: UnixStream,
    peer: PeerId,
    key: libp2p::identity::Keypair,
) -> Result<()> {
    let (client, mut bridge) = duplex(8192);
    let (tx, rx) = tokio::sync::oneshot::channel();
    let cut = async move {
        tokio::select! {
            biased;
            result = tokio::io::copy_bidirectional(&mut server, &mut bridge) => bail!("unplanned public loss {result:?}"),
            result = rx => result?,
        }
        drop(bridge);
        drop(server);
        anyhow::Ok(())
    };
    let observe = exercise_client(client, peer, key, async move |session| {
        pending_io(session, async {
            tx.send(())
                .map_err(|_| anyhow::anyhow!("cut controller lost"))
        })
        .await
    });
    tokio::try_join!(observe, cut)?;
    Ok(())
}

pub(super) struct Caller {
    pub owner: UserId,
    pub peer: PeerId,
    process: Child,
    control: UnixStream,
}

impl Caller {
    pub(super) async fn start(client: UnixStream) -> Result<Self> {
        // Pass the public RPC endpoint directly as stdin. No data proxy can
        // mask EOF or introduce its own EPIPE on abrupt process death.
        let dir = tempfile::Builder::new()
            .permissions(
                <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o700),
            )
            .tempdir_in("/tmp")?;
        let path = dir.path().join("control");
        let listener = UnixListener::bind(&path)?;
        let fd: OwnedFd = client.into_std()?.into();
        let process = Command::new(std::env::current_exe()?)
            .args(["native_pending_io_caller", "--ignored", "--nocapture"])
            .env_clear()
            .env("WW_CALLER_CONTROL", &path)
            .stdin(std::process::Stdio::from(fd))
            .kill_on_drop(true)
            .spawn()?;
        let (mut control, _) = timeout(Duration::from_secs(5), listener.accept()).await??;
        let mut public = [0; 32];
        timeout(Duration::from_secs(5), control.read_exact(&mut public)).await??;
        let owner = UserId::from_public_key(&ed25519_dalek::VerifyingKey::from_bytes(&public)?)?;
        let peer = libp2p::identity::PublicKey::from(
            libp2p::identity::ed25519::PublicKey::try_from_bytes(&public)?,
        )
        .to_peer_id();
        Ok(Self {
            owner,
            peer,
            process,
            control,
        })
    }

    pub(super) async fn kill_pending(mut self) -> Result<()> {
        ensure!(timeout(Duration::from_secs(8), self.control.read_u8()).await?? == b'P');
        let pid = self.process.id().context("lost caller")?;
        self.process.start_kill()?;
        let status = timeout(Duration::from_secs(2), self.process.wait()).await??;
        ensure!(status.signal() == Some(libc::SIGKILL));
        eprintln!("direct public caller pid={pid} signal=9 with three pending calls");
        Ok(())
    }
}

#[tokio::test]
#[ignore = "child role only"]
async fn native_pending_io_caller() -> Result<()> {
    let mut control = UnixStream::connect(std::env::var("WW_CALLER_CONTROL")?).await?;
    let fd = std::io::stdin().as_fd().try_clone_to_owned()?;
    let client = UnixStream::from_std(std::os::unix::net::UnixStream::from(fd))?;
    let identity = crate::keys::generate()?;
    control
        .write_all(identity.verifying_key().as_bytes())
        .await?;
    let key = crate::keys::to_libp2p(&identity)?;
    tokio::task::LocalSet::new()
        .run_until(exercise_client(
            client,
            key.public().to_peer_id(),
            key,
            async move |session| {
                pending_io(session, async {
                    control.write_all(b"P").await?;
                    std::future::pending().await
                })
                .await
            },
        ))
        .await
}
