use capnp::capability::{Client as AnyClient, FromClientHook};
use membrane::{call_failure_code, CallFailureCode, MethodProfile};
use system::auth_capnp::{signer, terminal, LoginStatus};
use system::system_capnp::executor;

use super::{failed, Membrane, LOGIN_SIGNER, WORKER};

const PROTOCOL: &str = "remote-executor-checkpoint";

pub(super) async fn run(membrane: Membrane) -> capnp::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let grant = membrane.graft_request().send().promise.await?;
    let grant = grant.get()?;
    if grant.has_runtime() || grant.has_identity() {
        return Err(failed("ordinary Cell received Runtime or Identity"));
    }
    let vat = grant.get_network()?.get_vat();
    let extras = grant.get_extras()?;
    match args.as_slice() {
        [role, recipient] if role == "publish" => {
            let worker: executor::Client = system::get_extra(&extras, WORKER).map_err(failed)?;
            let method = MethodProfile::new()
                .allow_method(executor::Client::bytecode_cid_request)
                .map_err(failed)?
                .method_keys()[0];
            let mut request = vat.get_listener()?.serve_authenticated_request();
            let mut params = request.get();
            params.set_protocol(PROTOCOL);
            params
                .reborrow()
                .init_cap()
                .set_as_capability(worker.client.hook);
            let mut policy = params.init_policy();
            let mut profile = policy.reborrow().init_profiles(1).get(0);
            profile.set_name("inspect");
            let mut allowed = profile.init_methods(1).get(0);
            allowed.set_interface_id(method.interface_id);
            allowed.set_ordinal(method.method_id);
            let mut entry = policy.init_recipients(1).get(0);
            entry.set_profile("inspect");
            entry.set_verifying_key(&hex::decode(recipient).map_err(failed)?);
            request
                .send()
                .promise
                .await
                .map_err(|error| failed(format!("VatListener.serveAuthenticated: {error}")))?;
            println!("published");
            std::future::pending().await
        }
        [role, peer, expected_cid, expected_status] if role == "login" => {
            let signer: signer::Client =
                system::get_extra(&extras, LOGIN_SIGNER).map_err(failed)?;
            let mut request = vat.get_dialer()?.dial_request();
            request.get().set_peer(&hex::decode(peer).map_err(failed)?);
            request.get().set_protocol(PROTOCOL);
            let connection = request
                .send()
                .promise
                .await
                .map_err(|error| failed(format!("VatClient.dial: {error}")))?;
            let client: AnyClient = connection.get()?.get_cap().get_as_capability()?;
            let terminal = terminal::Client::<executor::Owned>::new(client.hook);
            let mut login = terminal.login_request();
            login.get().set_signer(signer);
            let result = login
                .send()
                .promise
                .await
                .map_err(|error| failed(format!("Terminal.login: {error}")))?;
            let result = result.get()?;
            let status = result.get_status()?;
            match (expected_status.as_str(), status, result.has_session()) {
                ("denied", LoginStatus::Denied, false) => println!("denied without session"),
                ("granted", LoginStatus::Granted, true) => {
                    let worker = result.get_session()?;
                    let response = worker
                        .bytecode_cid_request()
                        .send()
                        .promise
                        .await
                        .map_err(|error| failed(format!("Executor.bytecodeCid: {error}")))?;
                    let cid = response.get()?.get_cid()?.to_str().map_err(failed)?;
                    if cid != expected_cid {
                        return Err(failed(format!(
                            "bytecodeCid {cid}, expected {expected_cid}"
                        )));
                    }
                    match worker.with_limits_request().send().promise.await {
                        Err(error)
                            if call_failure_code(&error)
                                == Some(CallFailureCode::PermissionDenied) => {}
                        Err(error) => return Err(failed(format!("Executor.withLimits: {error}"))),
                        Ok(_) => return Err(failed("Executor.withLimits unexpectedly succeeded")),
                    }
                    println!("verified bytecodeCid {cid}; withLimits denied");
                }
                (_, _, has_session) => {
                    return Err(failed(format!(
                        "Terminal.login returned {status:?} (session={has_session}), expected {expected_status}"
                    )));
                }
            }
            Ok(())
        }
        _ => Err(failed("unexpected remote-executor Cell arguments")),
    }
}
