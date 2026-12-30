//! Check prepared identity and both wire restriction boundaries without launching.
use super::*;
use crate::system_capnp::resource_limits;
use serde_json::{json, Value};

fn encode(request: &Value, mut limits: resource_limits::Builder<'_>) {
    if request.get("wasm").is_some() {
        limits.init_wasm();
        return;
    }
    let mut native = limits.reborrow().init_native();
    if let Some(period) = request["cpuPeriodMicros"].as_u64() {
        let mut rate = native.reborrow().init_rate();
        rate.set_period_micros(period);
        rate.set_quota_micros(request["cpuQuotaMicros"].as_u64().unwrap());
    }
    if let Some(n) = request["memoryBytes"].as_u64() {
        native.reborrow().init_memory_bytes().set_restrict_to(n);
    }
    if let Some(n) = request["pidsMax"].as_u64() {
        native.reborrow().init_pids_max().set_restrict_to(n);
    }
    if let Some(n) = request["nofile"].as_u64() {
        native.reborrow().init_nofile().set_restrict_to(n);
    }
    if let Some(n) = request["wallMillis"].as_u64() {
        native.reborrow().init_wall_millis().set_restrict_to(n);
    }
}

#[tokio::test]
async fn prepared_issuer_and_descendants() -> Result<()> {
    let image = Trial::RUST_BOOKWORM;
    let cid = manifest(image);
    let job = Case::Authority.job();
    let (engine, _) = cell::engine::runtime_engine()?;
    let (epochs, receiver) = watch::channel(Epoch::zero());
    let factory = ExecutionFactory::new(
        false,
        EpochGuard {
            issued_seq: 0,
            receiver,
        },
        engine,
        None,
        rpc::CachePolicy::Shared,
        crate::services::test_filesystem_resources(),
        None,
        Default::default(),
        ExecutionCeiling::default(),
    );
    ensure!(factory.begin().is_err());
    // An unreachable backend makes any unintended dispatch fail.
    let backend =
        capnp_rpc::new_future_client(async { Err(capnp::Error::failed("no supervisor".into())) });
    let factory = factory.with_native_direct(job.bind(backend, None));
    let attempt = factory.begin()?;
    ensure!(attempt.wasm_runtime.is_none());
    let issue = |bytes: &[u8], platform: &str| {
        let mut r = attempt.issuer.executor_request();
        let mut c = r.get().init_executable().init_container();
        c.set_manifest(bytes);
        c.set_platform(platform);
        r
    };
    for digest in [
        image.reference.split_once('@').unwrap().1,
        image.config_digest,
    ] {
        let mut invalid = cid[..4].to_vec();
        invalid.extend(hex::decode(&digest[7..])?);
        ensure!(issue(&invalid, PLATFORM).send().promise.await.is_err());
    }
    for platform in ["", "linux/amd64", "linux/arm64/v8"] {
        ensure!(issue(&cid, platform).send().promise.await.is_err());
    }
    let mut trailing = cid.clone();
    trailing.push(0);
    ensure!(issue(&trailing, PLATFORM).send().promise.await.is_err());
    let mut acquisition = issue(&cid, PLATFORM);
    acquisition.get().set_acquire(true);
    ensure!(acquisition.send().promise.await.is_err());
    let requests = [
        (json!({}), true),
        (json!({"memoryBytes":1610612736u64,"pidsMax":200}), true),
        (
            json!({"cpuPeriodMicros":100000,"cpuQuotaMicros":120000,"wallMillis":30000,"nofile":128}),
            true,
        ),
        (
            json!({"cpuPeriodMicros":50000,"cpuQuotaMicros":90000}),
            false,
        ),
        (
            json!({"cpuPeriodMicros":100000,"cpuQuotaMicros":999}),
            false,
        ),
        (json!({"memoryBytes":0}), false),
        (json!({"pidsMax":0}), false),
        (json!({"nofile":31}), false),
        (json!({"wallMillis":86400001}), false),
        (json!({"wasm":{}}), false),
    ];
    let mut grants = Vec::new();
    for (i, (request, ok)) in requests.iter().enumerate() {
        let mut r = issue(&cid, PLATFORM);
        encode(request, r.get().init_limits());
        let reply = r.send().promise.await;
        ensure!(reply.is_ok() == *ok);
        if *ok {
            let grant = reply?.get()?.get_executor()?;
            ensure!(grant.executable_cid_request().send().promise.await.is_err());
            grants.push(grant);
            let mut msg = capnp::message::Builder::new_default();
            encode(request, msg.init_root());
            let limits = Case::Authority
                .job()
                .limits
                .intersect(msg.get_root_as_reader()?)?;
            let mut expected = Case::Authority.job().limits;
            if i == 1 {
                expected.memory_bytes = 1536 << 20;
            }
            if i == 2 {
                expected.cpu_quota_micros = 120000;
                expected.nofile = 128;
                expected.wall_millis = 30000;
            }
            assert_eq!(limits, expected);
        }
    }
    let owner = UserId::from_public_key(&crate::keys::generate()?.verifying_key())?;
    attempt.seal().commit_for_test(owner, || Ok(()))?;
    for grant in &grants {
        ensure!(
            grant
                .executable_cid_request()
                .send()
                .promise
                .await?
                .get()?
                .get_cid()?
                == cid
        );
        for (request, ok) in &requests {
            let mut r = grant.with_limits_request();
            encode(request, r.get().init_limits());
            ensure!(r.send().promise.await.is_ok() == *ok);
        }
    }
    epochs.send_modify(|e| e.seq += 1);
    for grant in grants {
        ensure!(grant.executable_cid_request().send().promise.await.is_err());
        ensure!(grant.spawn_request().send().promise.await.is_err());
    }
    Ok(())
}
