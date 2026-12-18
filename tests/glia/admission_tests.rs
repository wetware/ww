//! Exercise the binding against the running root and use controlled watches
//! for races. No test hands a Process or Runtime to a compiler.
use super::{
    admission::{Generation, Grant, Mode, Role},
    *,
};
use authority::Epoch;
use cell::image::{FrozenMount, GuestTarget};
use cid::Cid;
use ed25519_dalek::VerifyingKey;
use release::descriptor::{verify_transport_root, AuthenticatedRelease};
use std::cell::RefCell;
use tokio::sync::{mpsc, watch};
use ww::{
    deployment::{Config, Deployment},
    services::{CompilationService, CompileRequest, Service},
};

fn authenticate(fixture: &Fixture, keys: &TrustedKeys) -> Result<AuthenticatedRelease> {
    let descriptor = fixture.descriptor.cid()?;
    let root = fixture.root;
    let routes = &fixture.routes;
    verify_transport_root(root, &routes[&format!("block/get:{root}")], descriptor)?;
    AuthenticatedRelease::authenticate(
        keys,
        &routes[&format!("cat:/ipfs/{root}/CHECKSUMS.txt")],
        &routes[&format!("cat:/ipfs/{root}/CHECKSUMS.txt.sig")],
        &routes[&format!("cat:/ipfs/{root}/RELEASE-DESCRIPTOR")],
        descriptor,
        &routes[&format!("block/get:{descriptor}")],
    )
}

fn recipient() -> VerifyingKey {
    SigningKey::from_bytes(&[19; 32]).verifying_key()
}

fn grant(generation: &Generation, mode: Mode) -> Grant<'_> {
    Grant {
        generation,
        recipient: recipient(),
        mode,
        roles: match mode {
            Mode::Source => &[Role::Driver, Role::Frontend, Role::Assembler],
            Mode::CoreWat | Mode::ComponentWat => &[Role::Driver, Role::Assembler],
        },
        overlay: None,
    }
}

// Bootstrap a real deployment over the retained root, with the same live
// receiver that guards Runtime.load. The other Host's admin response is only
// an observation. Neither the response nor the installed receipt is a grant.
async fn with_generation(
    client: &ipfs::HttpClient,
    active: Cid,
    release: &AuthenticatedRelease,
    check: impl AsyncFnOnce(&Generation) -> Result<()>,
) -> Result<()> {
    let (engine, _clock) = cell::engine::runtime_engine()?;
    let staging = tempfile::tempdir()?;
    let resources = crate::support::filesystem_resources();
    let (filesystem_scope, owner, finalizer, _) = resources.try_filesystem_scope()?;
    let boot = ipfs::BootClient::one_attempt(client.clone(), Duration::from_secs(30));
    let (_cancel, mut cancel) = watch::channel(false);
    let source = cell::image::inspect_source(active, &boot, &mut cancel).await?;
    let (tx, rx) = watch::channel(Epoch::zero());
    let mut deployment = tokio::time::timeout(
        Duration::from_secs(90),
        Deployment::bootstrap(
            Config {
                installed_baseline: Some(FrozenMount::new(source, GuestTarget::root())?),
                runtime_engine: engine.clone(),
                source: None,
                candidates: None,
                frozen_mounts: vec![],
                retained_source_roots: vec![active],
                ipfs_client: client.clone(),
                staging_dir: staging.path().to_owned(),
                filesystem_host: resources,
                filesystem_scope,
            },
            tx,
            rx.clone(),
        ),
    )
    .await??;
    assert_eq!(deployment.current_epoch().root, Some(active));

    let (compile, request_rx) = mpsc::channel(1);
    let (shutdown, stop) = watch::channel(());
    let service = tokio::task::spawn_blocking(move || CompilationService { request_rx }.run(stop));
    let generation = Generation::bind(rx, release.descriptor_cid(), engine, compile)?;
    check(&generation).await?;
    drop(shutdown);
    service.await??;
    deployment.shutdown().await;
    drop(deployment);
    drop(owner);
    finalizer.run().await?;
    let source = grant(&generation, Mode::Source);
    let closed = source
        .admit(recipient(), Mode::Source, release, no_read)
        .await;
    rejected(closed, "deployment closed");
    Ok(())
}

pub(super) async fn running_generation(
    client: &ipfs::HttpClient,
    active: Cid,
    keys: &TrustedKeys,
    first: &Fixture,
    next: &Fixture,
    install_next: impl std::future::Future<Output = Result<()>>,
) -> Result<()> {
    let release = authenticate(first, keys)?;
    let installed = authenticate(next, keys)?;
    with_generation(client, active, &release, async |generation| {
        let read = async |root, path: &'static str| {
            cell::image::read_verified_path(client, root, path).await
        };
        let source = grant(generation, Mode::Source);
        // Keep the original grant and watch across the disk update and recovery.
        install_next.await?;
        rejected(
            source
                .admit(recipient(), Mode::Source, &installed, no_read)
                .await,
            "unapproved release",
        );
        let set = source
            .admit(recipient(), Mode::Source, &release, read)
            .await?;
        assert_eq!(set.grant.mode, Mode::Source);
        for (role, tool) in [
            (Role::Driver, &set.driver),
            (Role::Frontend, set.frontend.as_ref().unwrap()),
            (Role::Assembler, &set.assembler),
        ] {
            let artifact = release
                .descriptor()
                .deployment
                .artifacts()
                .find(|a| a.path.strip_prefix("fhs/") == Some(role.path()))
                .unwrap();
            let expected =
                cell::routing_key::derive(&first.routes[&format!("cat:/ipfs/{}", artifact.root)]);
            generation.verify_executor(tool, expected).await?;
            if role == Role::Assembler {
                rejected(
                    generation.verify_executor(&set.driver, expected).await,
                    "wrong Executor bytecode",
                );
            }
        }
        drop(set);
        for mode in [Mode::CoreWat, Mode::ComponentWat] {
            let wat = grant(generation, mode);
            let set = wat.admit(recipient(), mode, &release, read).await?;
            assert!(set.frontend.is_none());
        }
        Ok(())
    })
    .await
}

pub(super) async fn mixed_overlay(
    client: &ipfs::HttpClient,
    mixed: Cid,
    keys: &TrustedKeys,
    first: &Fixture,
    next: &Fixture,
) -> Result<()> {
    let old = authenticate(first, keys)?;
    let baseline = authenticate(next, keys)?;
    with_generation(client, mixed, &baseline, async |generation| {
        let read = async |root, path: &'static str| {
            cell::image::read_verified_path(client, root, path).await
        };
        let mut wat = grant(generation, Mode::CoreWat);
        rejected(
            wat.admit(recipient(), wat.mode, &baseline, read).await,
            "SHA-256 mismatch: fhs/bin/glia/assembler.wasm",
        );
        // Approve the exact WAT pair independently of the files we read.
        let artifact = |release: &AuthenticatedRelease, role: Role| {
            release
                .descriptor()
                .deployment
                .artifacts()
                .find(|a| a.path.strip_prefix("fhs/") == Some(role.path()))
                .unwrap()
                .clone()
        };
        let approved = [
            artifact(&baseline, Role::Driver),
            artifact(&old, Role::Assembler),
        ];
        wat.overlay = Some(&approved);
        let set = wat.admit(recipient(), wat.mode, &baseline, read).await?;
        assert!(set.frontend.is_none());
        Ok(())
    })
    .await
}

fn rejected<T>(result: Result<T>, reason: &str) {
    let Err(error) = result else {
        panic!("expected rejection: {reason}")
    };
    assert!(error.to_string().contains(reason), "{error}");
}

async fn no_read(_: Cid, path: &'static str) -> Result<Vec<u8>> {
    panic!("unauthorized lookup of {path}")
}

// Small signed descriptors keep the negative controls independent of Kubo,
// the installed compiler fixtures and the native executable.
fn component(tag: u8) -> Vec<u8> {
    let mut bytes = wat::parse_str("(component)").unwrap();
    bytes.extend([0, 3, 1, b'g', tag]);
    bytes
}

fn signed() -> Result<AuthenticatedRelease> {
    let host = file(platform_path(platform())?, b"host");
    let Fixture {
        key,
        mut descriptor,
        ..
    } = Fixture::new(&host, b"kernel", b"status", None);
    let deployment = &mut descriptor.deployment;
    deployment.schema = 2;
    for (index, (role, _)) in TOOLS.iter().enumerate() {
        deployment.files.push(file(
            &format!("fhs/{}", role.path()),
            &component(index as u8),
        ));
    }
    deployment.files.sort_by(|a, b| a.path.cmp(&b.path));
    let (binding, manifest) = Fixture::manifest(&descriptor);
    let signature = key.sign(&manifest);
    let keys = TrustedKeys::from_bytes(&keyring(&key))?;
    AuthenticatedRelease::authenticate(
        &keys,
        &manifest,
        &signature.to_bytes(),
        &binding,
        descriptor.cid()?,
        &descriptor.encode()?,
    )
}

fn epoch() -> Epoch {
    Epoch {
        seq: 4,
        root: Some(cid(0x70, b"active")),
        head: vec![],
    }
}

async fn read(root: Cid, path: &'static str) -> Result<Vec<u8>> {
    assert_eq!(Some(root), epoch().root);
    Ok(component(
        TOOLS
            .iter()
            .position(|(role, _)| role.path() == path)
            .unwrap() as u8,
    ))
}

// Fast P3 selects the installation case by exact name. Exercise the same
// controls there and provide a standalone entry point without Kubo.
#[tokio::test]
async fn admission_controls() -> Result<()> {
    controls().await
}

pub(super) async fn controls() -> Result<()> {
    let release = signed()?;
    let (engine, _clock) = cell::engine::runtime_engine()?;
    tokio::task::LocalSet::new()
        .run_until(async {
            authorize_before_lookup(&release, &engine).await?;
            mixed_images_need_independent_overlay_approval(&release, &engine).await?;
            read_cannot_cross_retirement_even_if_root_returns(&release, &engine).await?;
            late_final_load_cannot_publish_a_partial_set(&release, &engine).await
        })
        .await
}

async fn authorize_before_lookup(
    release: &AuthenticatedRelease,
    engine: &cell::engine::RuntimeEngine,
) -> Result<()> {
    let (compile, mut queue) = mpsc::channel(1);
    let (tx, rx) = watch::channel(epoch());
    let generation = Generation::bind(rx, release.descriptor_cid(), engine.clone(), compile)?;
    let source = grant(&generation, Mode::Source);
    for (key, mode) in [
        (
            SigningKey::from_bytes(&[20; 32]).verifying_key(),
            Mode::Source,
        ),
        (recipient(), Mode::CoreWat),
        (recipient(), Mode::ComponentWat),
    ] {
        rejected(
            source.admit(key, mode, release, no_read).await,
            "tool grant denied",
        );
    }
    for roles in [
        [Role::Driver, Role::Assembler],
        [Role::Driver, Role::Frontend],
        [Role::Assembler, Role::Frontend],
    ] {
        let restricted = Grant {
            roles: &roles,
            ..source
        };
        rejected(
            restricted
                .admit(recipient(), Mode::Source, release, no_read)
                .await,
            "tool grant denied",
        );
    }
    let wat = grant(&generation, Mode::CoreWat);
    rejected(
        wat.admit(recipient(), Mode::Source, release, no_read).await,
        "tool grant denied",
    );
    let duplicate = Grant {
        roles: &[Role::Driver, Role::Assembler, Role::Assembler],
        ..source
    };
    rejected(
        duplicate
            .admit(recipient(), Mode::Source, release, no_read)
            .await,
        "tool grant denied",
    );
    let files = &release.descriptor().deployment.files;
    let assembler = files
        .iter()
        .find(|f| f.path.ends_with("/assembler.wasm"))
        .unwrap();
    let mut inventory = files.clone();
    inventory.retain(|a| a.path != assembler.path);
    let check = async |artifacts: &[Artifact], reason: &str| {
        let grant = Grant {
            overlay: Some(artifacts),
            ..source
        };
        rejected(
            grant.admit(recipient(), grant.mode, release, no_read).await,
            reason,
        );
    };
    check(&inventory, "missing tool").await;
    for size in [0, cell::sched::MAX_COMPONENT_BYTES as u64 + 1] {
        inventory.push(Artifact {
            size,
            ..assembler.clone()
        });
        check(&inventory, "invalid tool size").await;
        inventory.pop();
    }
    inventory.extend([assembler.clone(), assembler.clone()]);
    check(&inventory, "ambiguous tool").await;
    tx.send_modify(|e| e.root = Some(cid(0x70, b"other")));
    rejected(
        source
            .admit(recipient(), source.mode, release, no_read)
            .await,
        "stale",
    );
    assert!(queue.try_recv().is_err());
    Ok(())
}

// Deadlines bound a broken handshake. Only the watch, notifications and
// compile requests determine the order of the race.
async fn rendezvous<T>(
    admit: impl std::future::Future<Output = T>,
    peer: impl std::future::Future<Output = ()>,
) -> T {
    tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(admit, peer).0
    })
    .await
    .expect("admission handshake stalled")
}

fn complete(request: CompileRequest, tag: u8) {
    assert_eq!(request.bytecode, component(tag));
    let result = cell::engine::compile_component(&request.engine, &request.bytecode);
    assert!(request.result_tx.send(result.map_err(Into::into)).is_ok());
}

async fn mixed_images_need_independent_overlay_approval(
    release: &AuthenticatedRelease,
    engine: &cell::engine::RuntimeEngine,
) -> Result<()> {
    let (compile, mut queue) = mpsc::channel(1);
    let (_tx, rx) = watch::channel(epoch());
    let generation = Generation::bind(rx, release.descriptor_cid(), engine.clone(), compile)?;
    let mut wat = grant(&generation, Mode::CoreWat);
    rejected(
        wat.admit(recipient(), wat.mode, release, async |_, _| Ok(vec![]))
            .await,
        "size mismatch",
    );
    rejected(
        wat.admit(recipient(), wat.mode, release, async |_, _| {
            anyhow::bail!("unavailable")
        })
        .await,
        "unavailable",
    );
    let calls = RefCell::new(Vec::new());
    let overlay = async |root, path: &'static str| {
        calls.borrow_mut().push(path);
        if path == Role::Assembler.path() {
            Ok(component(3))
        } else {
            read(root, path).await
        }
    };
    rejected(
        wat.admit(recipient(), wat.mode, release, overlay).await,
        "SHA-256 mismatch",
    );
    assert!(queue.try_recv().is_err(), "loaded a partial set");
    let approved = [
        file("fhs/bin/glia/driver.wasm", &component(0)),
        file("fhs/bin/glia/assembler.wasm", &component(3)),
    ];
    wat.overlay = Some(&approved);
    calls.borrow_mut().clear();
    let load = async {
        for tag in [0, 3] {
            complete(queue.recv().await.unwrap(), tag);
        }
    };
    let set = rendezvous(wat.admit(recipient(), wat.mode, release, overlay), load).await;
    assert!(set?.frontend.is_none());
    assert_eq!(
        *calls.borrow(),
        [Role::Driver.path(), Role::Assembler.path()]
    );
    Ok(())
}

async fn read_cannot_cross_retirement_even_if_root_returns(
    release: &AuthenticatedRelease,
    engine: &cell::engine::RuntimeEngine,
) -> Result<()> {
    let (compile, mut queue) = mpsc::channel(1);
    let (tx, rx) = watch::channel(Epoch::zero());
    let bind = || {
        Generation::bind(
            rx.clone(),
            release.descriptor_cid(),
            engine.clone(),
            compile.clone(),
        )
    };
    rejected(bind(), "no active root");
    tx.send_replace(epoch());
    let generation = bind()?;
    let wat = grant(&generation, Mode::ComponentWat);
    let entered = tokio::sync::Notify::new();
    let resume = tokio::sync::Notify::new();
    let held = async |root, path: &'static str| {
        assert_eq!(path, Role::Driver.path());
        entered.notify_one();
        resume.notified().await;
        read(root, path).await
    };
    let retire = async {
        entered.notified().await;
        tx.send_modify(|e| {
            e.seq += 1;
            e.root = None;
        });
        tx.send_modify(|e| e.root = epoch().root);
        resume.notify_one();
    };
    let result = rendezvous(wat.admit(recipient(), wat.mode, release, held), retire).await;
    rejected(result, "stale");
    assert!(queue.try_recv().is_err());
    Ok(())
}

async fn late_final_load_cannot_publish_a_partial_set(
    release: &AuthenticatedRelease,
    engine: &cell::engine::RuntimeEngine,
) -> Result<()> {
    for close in [false, true] {
        let (compile, mut queue) = mpsc::channel(1);
        let (tx, rx) = watch::channel(epoch());
        let generation = Generation::bind(rx, release.descriptor_cid(), engine.clone(), compile)?;
        let source = grant(&generation, Mode::Source);
        // Real Runtime.load calls block on the production CompileRequest.
        // Retire only after the driver and frontend have both passed identity checks.
        let mut sender = Some(tx);
        let reply = async {
            for tag in [0, 1] {
                complete(queue.recv().await.unwrap(), tag);
            }
            let last = queue.recv().await.unwrap();
            if close {
                drop(sender.take());
            } else {
                sender.as_ref().unwrap().send_modify(|e| e.seq += 1);
            }
            complete(last, 2);
        };
        let result = rendezvous(source.admit(recipient(), source.mode, release, read), reply).await;
        rejected(result, if close { "closed" } else { "stale" });
    }
    Ok(())
}
