//! Exercise the real development policy with no provider, loader or compiler.
//! Only the bounded staging calls may run while the login is pending.
use super::*;
use authority::Epoch;
use std::cell::RefCell;
use tokio::sync::watch;
use ww::system_capnp::{execution_issuer, limit, stat};

struct Owner(VerifyingKey);
struct Pending;

impl executor::Server for Pending {}
impl stat::Server for Pending {}

struct Session(Vec<(String, executor::Client)>);

impl membrane::Server for Session {
    async fn graft(
        self: Rc<Self>,
        _: membrane::GraftParams,
        mut r: membrane::GraftResults,
    ) -> capnp::Result<()> {
        r.get().set_peer_id(b"test");
        r.get().set_stat(capnp_rpc::new_client(Pending));
        let mut list = r.get().init_extras(self.0.len() as u32);
        for (i, (name, client)) in self.0.iter().enumerate() {
            let mut item = list.reborrow().get(i as u32);
            item.set_name(name.as_str());
            item.init_cap()
                .set_as_capability(client.client.clone().hook);
        }
        Ok(())
    }
}

impl auth_policy::Server for Owner {
    async fn authorize(
        self: Rc<Self>,
        params: auth_policy::AuthorizeParams,
        mut r: auth_policy::AuthorizeResults,
    ) -> capnp::Result<()> {
        // This stub deliberately grants every key. Development must still
        // reject the wrong principal before staging a single image.
        assert!(!params.get()?.has_execution() && !params.get()?.has_available_runtime());
        let mut grant = r.get().init_decision().init_granted();
        let id = UserId::from_public_key(&self.0).unwrap();
        grant.reborrow().init_user_id().set_bytes(&id.to_bytes());
        let mut entries = Vec::new();
        for entry in params.get()?.get_applications()? {
            entries.push((
                entry.get_name()?.to_string()?,
                entry.get_cap().get_as_capability()?,
            ));
        }
        grant.set_session(capnp_rpc::new_client(Session(entries)));
        Ok(())
    }
}

#[derive(Default, Clone)]
struct Offers {
    images: Rc<RefCell<Vec<Vec<u8>>>>,
}

impl execution_issuer::Server for Offers {
    async fn executor(
        self: Rc<Self>,
        p: execution_issuer::ExecutorParams,
        mut r: execution_issuer::ExecutorResults,
    ) -> capnp::Result<()> {
        let p = p.get()?;
        assert!(matches!(
            p.get_limits()?.get_wasm()?.get_lifetime()?.which()?,
            limit::RestrictTo(FUEL)
        ));
        assert!(!p.get_single_use());
        assert!(!p.get_limits()?.has_native());
        use ww::system_capnp::executable;
        let image = match p.get_executable()?.which()? {
            executable::Cid(id) if p.get_acquire() => id?,
            _ => panic!("unexpected role acquisition"),
        };
        self.images.borrow_mut().push(image.to_vec());
        r.get().set_executor(capnp_rpc::new_client(Pending));
        Ok(())
    }
}

async fn check(program: Program, offer_command: bool) -> Result<()> {
    let root = cell::routing_key::derive(b"effective");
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
    let policy: auth_policy::Client = capnp_rpc::new_client(Development {
        generation: Generation::for_test(guard, root),
        recipient,
        owner: capnp_rpc::new_client(Owner(recipient)),
        program,
    });
    let offers = Offers::default();
    let authorize = |key: VerifyingKey| {
        let mut req = policy.authorize_request();
        req.get().set_verifying_key(key.as_bytes());
        req.get()
            .set_execution(capnp_rpc::new_client(offers.clone()));
        let mut names = vec![GRANT, WAT_GRANT, shell::NAME, "unknown"];
        if offer_command {
            names.push(COMMAND);
        }
        let mut apps = req.get().init_applications(names.len() as u32);
        for (i, name) in names.into_iter().enumerate() {
            let mut app = apps.reborrow().get(i as u32);
            app.set_name(name);
            let pending: executor::Client = capnp_rpc::new_client(Pending);
            app.init_cap().set_as_capability(pending.client.hook);
        }
        req.send().promise
    };
    let wrong = authorize(ww::keys::generate()?.verifying_key()).await?;
    assert!(matches!(
        wrong.get()?.get_decision()?.which()?,
        auth_policy::decision::Denied(())
    ));
    assert!(offers.images.borrow().is_empty());

    let result = authorize(recipient).await?;
    let auth_policy::decision::Granted(grant) = result.get()?.get_decision()?.which()? else {
        anyhow::bail!("owner denied");
    };
    let answer = grant.get_session()?.graft_request().send().promise.await?;
    let session = answer.get()?;
    assert!(!session.has_runtime());
    let mut names = session
        .get_extras()?
        .iter()
        .map(|e| Ok(e.get_name()?.to_string()?))
        .collect::<Result<Vec<_>>>()?;
    names.sort();
    let accepted = offer_command && program == Program::Accepted;
    let mut expected = vec![GRANT, WAT_GRANT, shell::NAME];
    if accepted || matches!(program, Program::Fixed(_)) {
        expected.push(COMMAND);
    }
    expected.sort();
    assert_eq!(names, expected);
    // Only the fixed profile uses the private issuer RPC. The accepted
    // loader is staged by the Host with the source application.
    let mut images = Vec::new();
    if let Program::Fixed(id) = program {
        images.push(id.to_bytes());
    }
    assert_eq!(*offers.images.borrow(), images);
    epochs.send_modify(|e| e.seq += 1);
    assert!(authorize(recipient).await.is_err());
    assert_eq!(*offers.images.borrow(), images);
    Ok(())
}

#[tokio::test]
async fn paired_login_forwards_only_named_applications_and_explicit_run_authority() -> Result<()> {
    check(Program::Denied, true).await?;
    check(Program::Fixed(cell::routing_key::derive(&[5])), true).await?;
    check(Program::Accepted, false).await?;
    check(Program::Accepted, true).await
}

mod counters;
