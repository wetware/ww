use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

pub struct Kubo {
    child: Child,
    repository: tempfile::TempDir,
    api: String,
    pub url: String,
}

impl Drop for Kubo {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn success(output: &Output) {
    assert!(
        output.status.success(),
        "command failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

impl Kubo {
    fn command(repository: &Path) -> Command {
        let mut command = Command::new("ipfs");
        command.env("IPFS_PATH", repository);
        command
    }

    pub fn start() -> Option<Self> {
        Self::start_with_swarm(false)
    }

    /// The test profile disables bootstrap and mDNS. Only explicitly
    /// connected loopback peers can supply blocks in swarm mode.
    pub fn start_with_swarm(loopback: bool) -> Option<Self> {
        if std::env::var_os("WW_TEST_REQUIRE_KUBO").is_none() {
            eprintln!("isolated Kubo case not executed; set WW_TEST_REQUIRE_KUBO=1");
            return None;
        }
        let version = Command::new("ipfs")
            .args(["version", "--number"])
            .output()
            .expect("WW_TEST_REQUIRE_KUBO requires ipfs on PATH");
        success(&version);
        assert_eq!(String::from_utf8_lossy(&version.stdout).trim(), "0.33.0");
        let repository = tempfile::tempdir().unwrap();
        for args in [
            vec!["init", "--profile=test"],
            vec!["config", "Addresses.API", "/ip4/127.0.0.1/tcp/0"],
            vec!["config", "Addresses.Gateway", "/ip4/127.0.0.1/tcp/0"],
            vec![
                "config",
                "--json",
                "Addresses.Swarm",
                if loopback {
                    r#"["/ip4/127.0.0.1/tcp/0"]"#
                } else {
                    "[]"
                },
            ],
        ] {
            success(
                &Self::command(repository.path())
                    .args(args)
                    .output()
                    .unwrap(),
            );
        }
        let child = Self::command(repository.path())
            .args([
                "daemon",
                if loopback {
                    "--routing=none"
                } else {
                    "--offline"
                },
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut kubo = Self {
            child,
            repository,
            api: String::new(),
            url: String::new(),
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Ok(api) = std::fs::read_to_string(kubo.repository.path().join("api")) {
                kubo.api = api.trim().to_owned();
                if kubo
                    .command_api()
                    .arg("id")
                    .output()
                    .unwrap()
                    .status
                    .success()
                {
                    let parts: Vec<_> = kubo.api.split('/').collect();
                    kubo.url = format!("http://{}:{}", parts[2], parts[4]);
                    return Some(kubo);
                }
            }
            assert!(Instant::now() < deadline, "isolated Kubo startup timed out");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn command_api(&self) -> Command {
        let mut command = Self::command(self.repository.path());
        command.arg(format!("--api={}", self.api));
        command
    }

    #[allow(dead_code)]
    pub fn bytes(&self, args: &[&str]) -> Vec<u8> {
        let output = self.command_api().args(args).output().unwrap();
        success(&output);
        output.stdout
    }
}
