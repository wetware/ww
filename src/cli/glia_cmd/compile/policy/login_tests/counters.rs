//! Exercise the real path resolver, policy and issuer with a counting Kubo
//! block endpoint. Exercise the fixed command with and without its raw block.
use super::*;
use authority::ExecutionIssuer;
use axum::{extract::Query, routing::post, Router};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use ww::launcher::issuance::ExecutionFactory;

type Blocks = HashMap<Cid, Vec<u8>>;

fn insert(blocks: &mut Blocks, codec: u64, bytes: Vec<u8>) -> Cid {
    let digest = cid::multihash::Multihash::wrap(0x12, &Sha256::digest(&bytes)).unwrap();
    let cid = Cid::new_v1(codec, digest);
    blocks.insert(cid, bytes);
    cid
}

// Tiny sorted DAG-PB directories. Include each child's cumulative Tsize.
fn directory(blocks: &mut Blocks, children: &[(&str, Cid, usize)]) -> (Cid, usize) {
    let mut node = Vec::new();
    let mut total = 0;
    for &(name, cid, mut size) in children {
        total += size;
        let mut link = vec![10, 36];
        link.extend(cid.to_bytes());
        link.extend([18, name.len() as u8]);
        link.extend(name.as_bytes());
        link.push(24);
        while size >= 128 {
            link.push(size as u8 | 128);
            size >>= 7;
        }
        link.push(size as u8);
        node.extend([18, link.len() as u8]);
        node.extend(link);
    }
    node.extend([10, 2, 8, 1]);
    total += node.len();
    (insert(blocks, 0x70, node), total)
}

#[tokio::test]
async fn provider_reads_start_only_after_login_commit_and_first_tool_use() -> Result<()> {
    tokio::task::LocalSet::new().run_until(check_reads()).await
}

async fn check_reads() -> Result<()> {
    let mut blocks = Blocks::new();
    let files = [
        (PATHS[2], &b"a"[..]),
        (PATHS[0], b"d"),
        (PATHS[1], b"f"),
        (shell::PATH, b"s"),
    ];
    let entries = files.map(|(path, bytes)| {
        let file = insert(&mut blocks, 0x55, bytes.to_vec());
        (path.rsplit('/').next().unwrap(), file, bytes.len())
    });
    let (tools, n) = directory(&mut blocks, &entries);
    let (bin, n) = directory(&mut blocks, &[("glia", tools, n)]);
    let (root, _) = directory(&mut blocks, &[("bin", bin, n)]);
    let fixed = cell::routing_key::derive(b"fixed");

    let reads = Arc::new(AtomicUsize::new(0));
    let blocks = Arc::new(std::sync::Mutex::new(blocks));
    let db = blocks.clone();
    let counter = reads.clone();
    let route = post(
        move |Query(query): Query<HashMap<String, String>>| async move {
            counter.fetch_add(1, Ordering::SeqCst);
            let id = query["arg"].parse::<Cid>().unwrap();
            db.lock()
                .unwrap()
                .get(&id)
                .cloned()
                .ok_or(axum::http::StatusCode::NOT_FOUND)
        },
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let client = ipfs::HttpClient::new(format!("http://{}", listener.local_addr()?));
    let server = tokio::spawn(async move {
        axum::serve(listener, Router::new().route("/api/v0/block/get", route))
            .await
            .unwrap()
    });
    let (epochs, receiver) = watch::channel(Epoch {
        seq: 1,
        root: Some(root),
        head: vec![],
    });
    let guard = EpochGuard {
        issued_seq: 1,
        receiver,
    };
    let recipient = ww::keys::generate()?.verifying_key();
    let installed = Installed::fixture(guard.receiver.clone(), client.clone(), &files);
    for (_, bytes) in files {
        let sibling = cell::routing_key::derive(bytes);
        assert_eq!(
            Program::Fixed(sibling).independent_of(&installed),
            Program::Denied
        );
    }
    let program = Program::Fixed(fixed).independent_of(&installed);
    assert_eq!(program, Program::Fixed(fixed));
    let generation = Generation::for_test(guard.clone(), root);
    let installed = Arc::new(installed);
    let shell = shell::image(&installed);
    assert_eq!(shell, Some(cell::routing_key::derive(b"s")));

    let (fs, resources) = cache::HostFsOwner::start(
        tokio::runtime::Handle::current(),
        cache::HostLimits::default(),
    )?;
    let (engine, _publisher) = cell::engine::runtime_engine()?;
    let (tx, mut compiler) = tokio::sync::mpsc::channel(1);
    let issuer = ExecutionFactory::new(
        false,
        guard.clone(),
        engine,
        Some(tx),
        rpc::CachePolicy::Isolated,
        resources,
        None,
        Default::default(),
        ExecutionCeiling::images(
            files
                .iter()
                .map(|(_, bytes)| cell::routing_key::derive(bytes))
                .chain([fixed]),
            Default::default(),
        )
        .with_direct_acquisition(fixed)
        .with_inline_runtime(),
    )
    .with_content_client(client);

    // Every accepted command reserves one of two slots. Retained aliases
    // must not exhaust the pool after cancelled or failed installations.
    let user = UserId::from_public_key(&recipient)?;
    let accepted = issuer
        .clone()
        .with_applications(Some(applications::provider(
            installed.clone(),
            recipient,
            shell,
            Some((generation.clone(), Program::Accepted)),
        )));
    let mut abandoned = Vec::new();
    for failure in 0..4 {
        let attempt = accepted.begin_for(recipient)?;
        let (_, client) = attempt
            .applications
            .iter()
            .find(|(name, _)| *name == COMMAND)
            .context("aborted login retained a program slot")?;
        abandoned.push(executor::Client {
            client: client.clone(),
        });
        match failure {
            0 => drop(attempt),
            1 => drop(attempt.seal()),
            2 => assert!(attempt
                .seal()
                .commit_for_test(user, || Err(capnp::Error::failed(
                    "session install failed".into()
                )))
                .is_err()),
            // Keep the command but drop the source. No receipt can arrive.
            _ => attempt.seal().commit_for_test(user, || Ok(()))?,
        }
    }
    drop(accepted);
    let stock = issuer
        .clone()
        .with_applications(Some(applications::provider(
            installed.clone(),
            recipient,
            shell,
            None,
        )));
    let attempt = stock.begin_for(recipient)?;
    assert_eq!(attempt.applications.len(), 3);
    assert!(attempt
        .applications
        .iter()
        .all(|(name, _)| *name != COMMAND));
    drop(attempt);
    drop(stock);

    let issuer = issuer.with_applications(Some(applications::provider(
        installed,
        recipient,
        shell,
        Some((generation.clone(), program)),
    )));
    let policy: auth_policy::Client = capnp_rpc::new_client(Development {
        recipient,
        generation,
        owner: capnp_rpc::new_client(Owner(recipient)),
        program,
    });
    let wrong_key = ww::keys::generate()?.verifying_key();
    let wrong = issuer.begin_for(wrong_key)?;
    assert!(wrong.applications.is_empty());
    let mut request = policy.authorize_request();
    request.get().set_verifying_key(wrong_key.as_bytes());
    request.get().set_execution(wrong.issuer.clone());
    let denied = request.send().promise.await?;
    assert!(matches!(
        denied.get()?.get_decision()?.which()?,
        auth_policy::decision::Denied(())
    ));
    drop(wrong);
    assert_eq!(reads.load(Ordering::SeqCst), 0);
    let mut committed = Vec::new();
    for (warm, commit) in [(true, false), (true, true), (false, false), (false, true)] {
        if warm {
            blocks.lock().unwrap().insert(fixed, b"fixed".to_vec());
        } else {
            blocks.lock().unwrap().remove(&fixed);
        }
        let before = reads.load(Ordering::SeqCst);
        let attempt = issuer.begin_for(recipient)?;
        let mut request = policy.authorize_request();
        request.get().set_verifying_key(recipient.as_bytes());
        request.get().set_execution(attempt.issuer.clone());
        let mut apps = request
            .get()
            .init_applications(attempt.applications.len() as u32);
        for (i, (name, client)) in attempt.applications.iter().enumerate() {
            let mut item = apps.reborrow().get(i as u32);
            item.set_name(*name);
            item.init_cap().set_as_capability(client.clone().hook);
        }
        let reply = tokio::time::timeout(Duration::from_secs(2), request.send().promise).await??;
        let sealed = attempt.seal();
        let auth_policy::decision::Granted(grant) = reply.get()?.get_decision()?.which()? else {
            anyhow::bail!("paired login denied");
        };
        let response = grant.get_session()?.graft_request().send().promise.await?;
        let extras = response.get()?.get_extras()?;
        assert_eq!(extras.len(), 4);
        let command = authority::get_extra::<executor::Client>(&extras, COMMAND)?;
        assert!(tokio::time::timeout(
            Duration::from_secs(2),
            command.executable_cid_request().send().promise
        )
        .await?
        .is_err());
        for name in [GRANT, WAT_GRANT, shell::NAME] {
            let tool = authority::get_extra::<executor::Client>(&extras, name)?;
            assert!(tool.executable_cid_request().send().promise.await.is_err());
            if !commit {
                abandoned.push(tool);
            }
        }
        assert_eq!(reads.load(Ordering::SeqCst), before);
        if commit {
            sealed.commit_for_test(user, || Ok(()))?;
            let result = command.executable_cid_request().send().promise.await?;
            assert_eq!(result.get()?.get_cid()?, fixed.to_bytes());
            committed.push(command);
            assert_eq!(reads.load(Ordering::SeqCst), before);
            for (name, bytes) in [(GRANT, b"d"), (WAT_GRANT, b"d"), (shell::NAME, b"s")] {
                let tool = authority::get_extra::<executor::Client>(&extras, name)?;
                let identity = tool.executable_cid_request().send().promise.await?;
                assert_eq!(
                    identity.get()?.get_cid()?,
                    cell::routing_key::derive(bytes).to_bytes()
                );
                committed.push(tool);
            }
            assert!(reads.load(Ordering::SeqCst) > before);
        } else {
            abandoned.push(command);
        }
    }
    let before = reads.load(Ordering::SeqCst);
    for command in abandoned {
        assert!(command
            .executable_cid_request()
            .send()
            .promise
            .await
            .is_err());
    }
    epochs.send_modify(|e| e.seq += 1);
    assert!(issuer.begin().is_err());
    for old in committed {
        assert!(old.executable_cid_request().send().promise.await.is_err());
    }
    assert_eq!(reads.load(Ordering::SeqCst), before);
    assert!(matches!(
        compiler.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
    server.abort();
    drop(issuer);
    fs.shutdown().await?;
    Ok(())
}
