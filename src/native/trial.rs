//! Operator pins for disposable v5 trials. The launcher checks the binary
//! pair and supplies the archive pin independently to the supervisor.
//! The caller cannot select a different image through a spawn request.
use super::{Job, Limits, Trial};

#[derive(Clone, Copy)]
#[non_exhaustive]
pub struct TrialImage {
    pub reference: &'static str,
    pub manifest_digest: &'static str,
    pub config_digest: &'static str,
    pub store_sha256: &'static str,
    pub store_bytes: u64,
    program: &'static str,
    limits: Limits,
}

impl Trial {
    pub const SUPERVISOR_SHA256: &'static str =
        "d3441fa3911fac46b63e0177edc2852b497b2d22b6140807504d73ba09bbfa86";
    pub const ADAPTER_SHA256: &'static str =
        "7fea0acdcc51102ba285a24675bfcd13239f537af6bdb8361730de3f813a9c54";

    pub const ALPINE: TrialImage = TrialImage {
        reference: "docker.io/library/alpine@sha256:49340b346798875b5592e5d420241f2f9cfba5f47e62ebb1446a1b34734e898f",
        manifest_digest: "sha256:e233f2058b0628266762f745a2c17e623b418e0090f47d223909d1f9a7d4367e",
        config_digest: "sha256:062964a69725bb96611dae2ac911a5a1ab3f8d32fe6f096f267d77f09e55a99c",
        store_sha256: "c2fd2d92094a5bae298f9420c88b873a9318064faaa58948b1fa7517d703bc1c",
        store_bytes: 8_824_832,
        program: "/bin/sh",
        limits: Limits {
            memory_bytes: 64 << 20,
            pids_max: 16,
            cpu_quota_micros: 50_000,
            cpu_period_micros: 100_000,
            nofile: 128,
            wall_millis: 10_000,
        },
    };

    pub const RUST_BOOKWORM: TrialImage = TrialImage {
        reference: "docker.io/library/rust@sha256:2c873f08f668851095c2df73442a1a3097ba696d5a3ad46b05b52b69cf6b2e19",
        manifest_digest: "sha256:6a95e4eeb07e591f7f06854107c1a03023ed8f6ee4dc1cb6135beecbe5362f2f",
        config_digest: "sha256:f81ee763abb49ed0a3f4ff2ac17c09dac0986d84d9724beda82e0e629d198391",
        store_sha256: "c29b7534f21b6e2e62768812d9c29c2570165b48ff453225611ddfb3f857aba9",
        store_bytes: 1_476_502_528,
        program: "/bin/bash",
        limits: Limits {
            memory_bytes: 1536 << 20,
            pids_max: 128,
            cpu_quota_micros: 180_000,
            cpu_period_micros: 100_000,
            nofile: 1024,
            wall_millis: 90_000,
        },
    };
}

impl TrialImage {
    pub fn job(self) -> Job {
        Job {
            reference: self.reference.into(),
            manifest_digest: self.manifest_digest.into(),
            config_digest: self.config_digest.into(),
            adapter_sha256: Trial::ADAPTER_SHA256.into(),
            default_argv: vec![self.program.into()],
            fixed_command: false,
            receipt: None,
            limits: self.limits,
        }
    }
}
