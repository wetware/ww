//! Personal owner policy on a pinned loopback Host, without a command grant.
use super::*;
use libp2p::swarm::{dial_opts::DialOpts, DialError};
use libp2p_stream::OpenStreamError;

async fn probe(
    address: Multiaddr,
    pin: PeerId,
    credential: &SigningKey,
    presentations: &mut usize,
) -> Result<LoginStatus> {
    let mut swarm = client_swarm()?;
    let transport = *swarm.local_peer_id();
    ensure!(transport != pin);
    ensure!(transport != ww::keys::to_libp2p(credential)?.public().to_peer_id());
    let mut control = swarm.behaviour().new_control();
    swarm.dial(DialOpts::peer_id(pin).addresses(vec![address]).build())?;
    loop {
        match swarm.select_next_some().await {
            SwarmEvent::ConnectionEstablished { peer_id, .. } => {
                ensure!(peer_id == pin);
                break;
            }
            SwarmEvent::OutgoingConnectionError { error, .. } => return Err(error.into()),
            _ => {}
        }
    }

    let login = async {
        let vat = terminal(&mut control, pin).await?;
        let mut request = vat.bootstrap.login_request();
        request.get().set_signer(signer_for(credential));
        // Count presentations, even if the remote Terminal never calls sign.
        *presentations += 1;
        let response = request.send().promise.await?;
        let result = response.get()?;
        let status = result.get_status()?;
        ensure!(result.has_session() == (status == LoginStatus::Granted));
        if status == LoginStatus::Granted {
            let graft = result.get_session()?.graft_request().send().promise.await?;
            let grant = graft.get()?;
            ensure!(grant.get_peer_id()? == pin.to_bytes());
            ensure!(!grant.has_identity() && !grant.has_runtime());
            ensure!(grant.get_extras()?.is_empty());
            ensure!(grant.has_authority() && grant.has_stat());
            let network = grant.get_network()?;
            let stream = network.get_stream();
            let vat = network.get_vat();
            let http = network.get_http();
            ensure!(stream.has_listener() && stream.has_dialer());
            ensure!(vat.has_listener() && vat.has_dialer());
            ensure!(http.has_listener() && !http.has_dialer());
            let routing = grant.get_routing()?;
            ensure!(routing.has_finder() && routing.has_announcer());
            let snapshot = grant.get_stat()?.snapshot_request().send().promise.await?;
            ensure!(!snapshot.get()?.get_stat()?.get_listen_addrs()?.is_empty());
        }
        Ok(status)
    };
    tokio::select! {
        result = login => result,
        _ = async { while swarm.next().await.is_some() {} } => bail!("client swarm stopped"),
    }
}

async fn exercise_owner(home: &Path, port: u16, enabled: bool) -> Result<()> {
    // Only the port varies in this isolated test. Neither discovery nor the
    // admin API supplies the pin. Changing the login key cannot change it.
    let address: Multiaddr = format!("/ip4/127.0.0.1/tcp/{port}").parse()?;
    let path = home.join(".ww/identity");
    let owner = ww::keys::load(path.to_str().context("identity path")?)?;
    let pin = ww::keys::to_libp2p(&owner)?.public().to_peer_id();
    let mut presentations = 0;
    if !enabled {
        let err = probe(address, pin, &owner, &mut presentations)
            .await
            .unwrap_err();
        ensure!(
            matches!(
                err.downcast_ref::<OpenStreamError>(),
                Some(OpenStreamError::UnsupportedProtocol(_))
            ),
            "{err:#}"
        );
        ensure!(presentations == 0);
        return Ok(());
    }

    let unrelated = ww::keys::generate()?;
    let wrong = ww::keys::to_libp2p(&unrelated)?.public().to_peer_id();
    let err = probe(address.clone(), wrong, &owner, &mut presentations)
        .await
        .unwrap_err();
    ensure!(
        matches!(err.downcast_ref::<DialError>(), Some(DialError::WrongPeerId { obtained, .. }) if *obtained == pin),
        "{err:#}"
    );
    ensure!(presentations == 0);
    ensure!(probe(address.clone(), pin, &owner, &mut presentations).await? == LoginStatus::Granted);
    ensure!(presentations == 1);
    ensure!(probe(address, pin, &unrelated, &mut presentations).await? == LoginStatus::Denied);
    ensure!(presentations == 2);
    Ok(())
}

async fn boot_owner(enabled: bool) -> Result<()> {
    let _guard = e2e_lock().await;
    let (kubo, client) = require_kubo().await;
    let home = tempfile::tempdir()?;
    ww::keys::save(&ww::keys::generate()?, &home.path().join(".ww/identity"))?;
    let admin = unused_addr().await;
    let listen = unused_addr().await;
    let mut options = NodeOptions::installed(Some(unused_addr().await));
    options.insecure_ephemeral = false;
    options.listen_addr = Some(listen);
    if enabled {
        let policy = Path::new("target/owner-policy.wasm")
            .canonicalize()
            .context("run make owner-policy")?;
        options
            .mounts
            .push(format!("{}:/boot/auth.wasm", policy.display()));
    }
    let mut node = RunningNode::spawn(home.path(), admin, kubo, &options);
    wait_for_ready(&client, &format!("http://{admin}/readyz"), &mut node).await;
    tokio::time::timeout(
        EXIT_TIMEOUT,
        tokio::task::LocalSet::new().run_until(exercise_owner(home.path(), listen.port(), enabled)),
    )
    .await
    .context("owner Terminal timeout")
    .and_then(|r| r)
    .with_context(|| node.logs())?;
    node.close_stdin();
    let status = node.wait(EXIT_TIMEOUT).await;
    ensure!(status.success(), "{}", node.logs());
    Ok(())
}

#[tokio::test]
#[ignore = "requires make std owner-policy and Kubo"]
async fn rust_pid0_policy_owner_same_key() -> Result<()> {
    boot_owner(true).await
}

#[tokio::test]
#[ignore = "requires make std and Kubo"]
async fn rust_pid0_policy_absent_disables_terminal() -> Result<()> {
    boot_owner(false).await
}
