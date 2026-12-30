//! One pinned offline build through the ordinary Terminal and Process path.
//! Only the guest executes the entry point. The Host never extracts the tar.
use super::*;
use ring::digest::{digest, SHA256};
use serde_json::{json, Value};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const BUNDLE_PIN: &str = "0d4ccf914c520310b37def36b4bafe1033df035504c5a7739959b46f78027b75";
const JOB_PIN: &str = "1229e9859c2385f77268c7bb4fa578defff0935264dde1eacd2e77d4e471b61a";
const WRITE_SIZE: usize = 128 * 1024;

pub(super) struct Workload {
    pub(super) entry: String,
    context: Vec<u8>,
    plan: Value,
}

fn verified(path: &Path, pin: &str, max: u64) -> Result<Vec<u8>> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= max,
        "invalid type or length for {path:?}"
    );
    let mut bytes = Vec::with_capacity(meta.len() as usize + 1);
    file.take(meta.len() + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == meta.len() && hex::encode(digest(&SHA256, &bytes)) == pin,
        "digest mismatch for {path:?}"
    );
    Ok(bytes)
}

impl Workload {
    pub(super) fn load() -> Result<Self> {
        let root = PathBuf::from(
            std::env::var_os("WW_TEST_NATIVE_AUTHORITY")
                .context("missing WW_TEST_NATIVE_AUTHORITY")?,
        );
        let meta = root.symlink_metadata()?;
        // SAFETY: geteuid has no preconditions.
        let uid = unsafe { libc::geteuid() };
        ensure!(
            meta.is_dir() && meta.uid() == uid && meta.mode() & 0o077 == 0,
            "expected a private authority directory"
        );
        let manifest = verified(&root.join("SHA256SUMS"), BUNDLE_PIN, 4096)?;
        let mut files = std::collections::HashMap::new();
        // Only the independently pinned manifest supplies relative names.
        for line in std::str::from_utf8(&manifest)?.lines() {
            let (pin, name) = line.split_once("  ./").context("invalid bundle record")?;
            let bytes = verified(&root.join(name), pin, 128 << 20)?;
            if matches!(name, "job.json" | "entry.sh" | "context.tar") {
                files.insert(name, bytes);
            }
        }
        let job = &files["job.json"];
        ensure!(
            hex::encode(digest(&SHA256, job)) == JOB_PIN,
            "unapproved authority job"
        );
        let plan: Value = serde_json::from_slice(job)?;
        let image = Case::Authority.image();
        let limits = Case::Authority.job().limits;
        ensure!(
            plan["image"]
                == json!({
                    "reference": image.reference, "platform": "linux/arm64",
                    "manifest_digest": image.manifest_digest, "config_digest": image.config_digest,
                    "store_bytes": image.store_bytes, "store_sha256": image.store_sha256
                }),
            "authority image mismatch"
        );
        ensure!(
            plan["limits"]
                == json!({
                    "memoryBytes": limits.memory_bytes, "cpuPeriodMicros": limits.cpu_period_micros,
                    "cpuQuotaMicros": limits.cpu_quota_micros, "pidsMax": limits.pids_max,
                    "nofile": limits.nofile, "wallMillis": limits.wall_millis
                }),
            "authority limits mismatch"
        );
        // Retain exactly the verified buffers through dispatch, never reopen a path.
        let mut take = |name: &str| -> Result<Vec<u8>> {
            let bytes = files.remove(name).context("missing job file")?;
            let item = &plan["files"][name];
            ensure!(
                item["size"] == bytes.len()
                    && item["sha256"] == hex::encode(digest(&SHA256, &bytes)),
                "authority job file mismatch for {name}"
            );
            Ok(bytes)
        };
        let entry = String::from_utf8(take("entry.sh")?)?;
        let context = take("context.tar")?;
        eprintln!(
            "authority bundle={BUNDLE_PIN} job={JOB_PIN} memory_bytes={}",
            limits.memory_bytes
        );
        Ok(Self {
            entry,
            context,
            plan,
        })
    }

    pub(super) async fn run(self, session: UserSession<'_>) -> Result<()> {
        let executor = checked_grant(&session, Trial::RUST_BOOKWORM).await?;
        let err = launch(&executor, "exit 0")
            .await
            .err()
            .context("unapproved authority command accepted")?;
        ensure!(err.to_string().contains("native launch denied"));
        let mut restrict = executor.with_limits_request();
        restrict.get().set_single_use(true);
        let once = restrict.send().promise.await?.get()?.get_executor()?;
        let mut spawn = once.spawn_request();
        spawn.get().set_pipe_stderr(true);
        let mut args = spawn.get().init_args(3);
        args.set(0, "/bin/sh");
        args.set(1, "-ec");
        args.set(2, self.entry.as_str());
        let reply = spawn.send().promise.await?;
        let id = rpc::CellInstanceId::from_bytes(reply.get()?.get_instance_id()?.get_bytes()?)?;
        eprintln!("instance={:02x?}", id.as_bytes());
        let child = reply.get()?.get_process()?;
        let (input, out, err) = tokio::try_join!(
            child.stdin_request().send().promise,
            child.stdout_request().send().promise,
            child.stderr_request().send().promise,
        )?;
        let input = input.get()?.get_stream()?;
        let send = async {
            let start = Instant::now();
            for chunk in self.context.chunks(WRITE_SIZE) {
                let mut write = input.write_request();
                write.get().set_data(chunk);
                write.send().promise.await?;
            }
            input.close_request().send().promise.await?;
            eprintln!(
                "transfer_bytes={} transfer_ms={}",
                self.context.len(),
                start.elapsed().as_millis()
            );
            anyhow::Ok(())
        };
        let wait = async {
            let status = child.wait_request().send().promise.await?;
            anyhow::Ok(status.get()?.get_exit_code())
        };
        let ((), stdout, stderr, status) = tokio::try_join!(
            send,
            drain(out.get()?.get_stream()?),
            drain(err.get()?.get_stream()?),
            wait
        )?;
        eprintln!(
            "authority exit={status} stdout_eof={} stderr_eof={}",
            stdout.len(),
            stderr.len()
        );
        if !stderr.is_empty() {
            eprintln!("{}", String::from_utf8_lossy(&stderr));
        }
        let output = std::str::from_utf8(&stdout)?;
        eprint!("{output}");
        ensure!(status == 0, "authority exit {status}");
        self.check_output(output)
    }

    fn check_output(&self, output: &str) -> Result<()> {
        // Ignore variable filesystem samples and timings. Require the exact
        // ordered phase records, including the identity of each tested build.
        let mut records = output.lines().map(str::trim).filter(|s| {
            s.starts_with("input:")
                || s.starts_with("setup_ns=")
                || s.contains(" build_ns=")
                || s.contains("wetware-authority ")
                || s.contains("  ../target/debug/deps/authority-")
                || s.ends_with("  Cargo.lock")
                || s.ends_with("  crates/authority/src/epoch.rs")
                || s.starts_with("test ")
                || s.starts_with("AUTHORITY ")
        });
        let mut next = || records.next().context("missing authority result");
        ensure!(next()? == "input: OK", "input verification missing");
        ensure!(next()?.ends_with(" pid=1"), "unexpected setup PID");
        let mut cold = "";
        for (i, phase, count) in [(0, "cold", 166), (1, "unchanged", 0), (2, "incremental", 1)] {
            let build = next()?;
            ensure!(
                build
                    .strip_prefix(&format!("{phase} build_ns="))
                    .and_then(|s| s.strip_suffix(&format!(" pid=1 compiled={count}")))
                    .is_some_and(|s| s.parse::<u64>().is_ok()),
                "unexpected {phase} build: {build}"
            );
            let action = if i == 1 { "Fresh" } else { "Compiling" };
            ensure!(
                next()?.starts_with(&format!("{action} wetware-authority ")),
                "wrong {phase} package"
            );
            let (exe, _) = next()?
                .split_once("  ../target/debug/deps/authority-")
                .context("missing binary")?;
            ensure!(
                exe.len() == 64 && hex::decode(exe).is_ok(),
                "invalid executable digest"
            );
            if i == 0 {
                cold = exe;
            }
            ensure!(
                (exe == cold) == (i != 2),
                "unexpected {phase} executable digest"
            );
            let lock = next()?
                .strip_suffix("  Cargo.lock")
                .context("missing lock")?;
            ensure!(self.plan["source"]["lock_sha256"] == lock, "lock changed");
            let source = next()?
                .strip_suffix("  crates/authority/src/epoch.rs")
                .context("missing source")?;
            let expect = if i == 2 {
                "after_sha256"
            } else {
                "before_sha256"
            };
            ensure!(
                self.plan["workload"][expect] == source,
                "unexpected {phase} source"
            );
            let passed = &self.plan["workload"]["expected_passed"][i];
            ensure!(
                next()?.starts_with(&format!(
                "test result: ok. {passed} passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;"
            )),
                "unexpected {phase} test result"
            );
        }
        let test = self.plan["workload"]["test"]
            .as_str()
            .context("missing edit test")?;
        ensure!(
            next()? == format!("test {test} ... ok"),
            "edited test did not pass"
        );
        ensure!(
            next()? == "AUTHORITY PASS"
                && records.next().is_none()
                && output.trim_end().ends_with("AUTHORITY PASS"),
            "invalid authority completion"
        );
        Ok(())
    }
}

pub(super) async fn drain(stream: byte_stream::Client) -> Result<Vec<u8>> {
    let mut bytes = vec![];
    loop {
        let mut read = stream.read_request();
        read.get().set_max_bytes(64 * 1024);
        let reply = read.send().promise.await?;
        let data = reply.get()?.get_data()?;
        if data.is_empty() {
            return Ok(bytes);
        }
        ensure!(
            bytes.len() + data.len() <= 1024 * 1024,
            "oversized authority output"
        );
        bytes.extend_from_slice(data);
    }
}

// Exercise the real Host and both RPC links against a recorded response.
// No VM, executable, or public network endpoint participates in this test.
#[tokio::test]
#[ignore = "requires the pinned authority directory only"]
async fn authority_fixture_replay() -> Result<()> {
    use capnp_rpc::{rpc_twoparty_capnp::Side, twoparty::VatNetwork};
    use tokio::io::AsyncReadExt;
    struct Replay(String);
    impl backend::Server for Replay {
        async fn image(
            self: Rc<Self>,
            _: backend::ImageParams,
            mut out: backend::ImageResults,
        ) -> capnp::Result<()> {
            let rust = Trial::RUST_BOOKWORM;
            let mut image = out.get();
            image.set_digest(rust.reference.split_once('@').unwrap().1);
            image.set_platform("linux/arm64");
            image.set_manifest_digest(rust.manifest_digest);
            image.set_config_digest(rust.config_digest);
            image.set_cell_sha256(Trial::ADAPTER_SHA256);
            image.set_supports_wall_limit(true);
            Ok(())
        }
        async fn spawn(
            self: Rc<Self>,
            params: backend::SpawnParams,
            mut out: backend::SpawnResults,
        ) -> capnp::Result<()> {
            let p = params.get()?;
            assert!(p.get_pipe_stderr() && p.get_accept_clean_refusal() && !p.has_membrane());
            assert!(p.get_env()?.is_empty() && p.get_binds()?.is_empty());
            assert_eq!(p.get_cwd()?.to_str()?, "/");
            let args = p.get_args()?;
            assert_eq!(args.len(), 3);
            assert_eq!(args.get(0)?.to_str()?, "/bin/sh");
            assert_eq!(args.get(1)?.to_str()?, "-ec");
            assert_eq!(
                hex::encode(digest(&SHA256, args.get(2)?.as_bytes())),
                "19a6560b30e3d08bb715b2d5788a52b532354cbe673f08bf3a060a4f85df618a"
            );
            let l = p.get_limits()?;
            assert_eq!(
                (
                    l.get_memory_bytes(),
                    l.get_cpu_quota_micros(),
                    l.get_cpu_period_micros(),
                    l.get_pids_max(),
                    l.get_nofile(),
                    l.get_wall_millis()
                ),
                (2304 << 20, 180000, 100000, 128, 1024, 90000)
            );
            let (stdin, mut receiver) = duplex(WRITE_SIZE);
            let (stdout, mut writer) = duplex(128);
            let (done, cleanup) = rpc::cleanup_channel();
            let process = rpc::ProcessImpl::new(
                capnp_rpc::new_client(rpc::ByteStreamImpl::new(stdin, rpc::StreamMode::WriteOnly)),
                capnp_rpc::new_client(rpc::ByteStreamImpl::new(stdout, rpc::StreamMode::ReadOnly)),
                simulated::output(b"").await,
                cleanup,
                rpc::TerminationHandle::new(watch::channel(false).0),
            );
            tokio::task::spawn_local(async move {
                let mut buf = vec![0; WRITE_SIZE];
                let mut hash = ring::digest::Context::new(&SHA256);
                let mut total = 0;
                loop {
                    let n = receiver.read(&mut buf).await.unwrap();
                    if n == 0 {
                        break;
                    }
                    hash.update(&buf[..n]);
                    total += n;
                }
                assert_eq!(total, 122757120);
                assert_eq!(
                    hex::encode(hash.finish()),
                    "4228b63d0aafea89add1c8f2211aeed5aacf3a39cbea1b69aef79e6c52254e92"
                );
                writer.write_all(self.0.as_bytes()).await.unwrap();
                drop(writer);
                done.cleaned(0);
            });
            out.get().init_instance_id().set_bytes(&[7; 32]);
            out.get().set_process(capnp_rpc::new_client(process));
            Ok(())
        }
    }

    assert_eq!(Case::Cargo.job().limits.memory_bytes, 1536 << 20);
    let workload = Workload::load()?;
    let path = PathBuf::from(std::env::var("WW_TEST_NATIVE_AUTHORITY")?)
        .join("evidence/replay/rust-bookworm.output");
    let log = String::from_utf8(verified(
        &path,
        "f3150c9e8fbc91a9ef655f453e72511482ad9ff37fedc2eb0f0d3db67d1d5b69",
        1 << 20,
    )?)?;
    let output = log[log.find("input: OK").unwrap()..].to_string();
    workload.check_output(&output)?;
    for marker in [
        "compiled=166",
        "compiled=0",
        "66 passed",
        "Cargo.lock",
        "crates/authority/src/epoch.rs",
        "AUTHORITY PASS",
    ] {
        assert!(
            workload
                .check_output(&output.replacen(marker, "invalid", 1))
                .is_err(),
            "{marker}"
        );
    }
    tokio::task::LocalSet::new()
        .run_until(async {
            let (client, server) = duplex(8192);
            let (r, w) = futures::AsyncReadExt::split(server.compat());
            let network = VatNetwork::new(r, w, Side::Server, Default::default());
            let mock: backend::Client = capnp_rpc::new_client(Replay(output));
            let driver =
                ManagedRpc::spawn(ManagedRpcSystem::new(Box::new(network), Some(mock.client)));
            let (a, b) = std::os::unix::net::UnixStream::pair()?;
            a.set_nonblocking(true)?;
            b.set_nonblocking(true)?;
            let relay = tokio::net::UnixStream::from_std(b)?;
            timeout(Duration::from_secs(30), async {
                tokio::try_join!(
                    trial(Case::Authority, client, Control::Guest(a), Some(workload)),
                    Shutdown::Planned.relay(relay, driver.shutdown_handle())
                )?;
                driver.await??;
                anyhow::Ok(())
            })
            .await?
        })
        .await
}
