//! Publish an image-bound Executor for the operator-provisioned recipient.
use std::io::Read;
use std::path::{Path, PathBuf};

use membrane::{MethodCaptureError, MethodKey, MethodProfile};
use system::{auth_capnp, system_capnp};
use system_capnp::{byte_stream, executor, membrane as graft, process};

use crate::Membrane;

pub(super) struct BootPolicy {
    verifying_key: [u8; 32],
    image: PathBuf,
    command: Option<String>,
}

impl BootPolicy {
    pub(super) fn from_env() -> capnp::Result<Option<Self>> {
        let key = std::env::var("WW_COMMAND_RECIPIENT");
        let image = std::env::var("WW_COMMAND_IMAGE");
        match (key, image) {
            (Err(std::env::VarError::NotPresent), Err(std::env::VarError::NotPresent)) => Ok(None),
            (Ok(key), Ok(image)) => {
                let mut verifying_key = [0; 32];
                hex::decode_to_slice(key, &mut verifying_key).map_err(|_| {
                    capnp::Error::failed(
                        "WW_COMMAND_RECIPIENT requires a hex-encoded Ed25519 verifying key".into(),
                    )
                })?;
                let root = std::env::var("WW_ROOT")
                    .map_err(|e| capnp::Error::failed(format!("WW_ROOT: {e}")))?;
                Ok(Some(Self {
                    verifying_key,
                    image: image_path(&root, &image)?,
                    command: command_export(&image),
                }))
            }
            _ => Err(capnp::Error::failed(
                "command grant requires both WW_COMMAND_RECIPIENT and WW_COMMAND_IMAGE".into(),
            )),
        }
    }
}

fn image_path(root: &str, path: &str) -> capnp::Result<PathBuf> {
    let invalid_path = || {
        capnp::Error::failed(
            "WW_COMMAND_IMAGE requires an absolute effective-FHS file path with normal components"
                .into(),
        )
    };
    let relative = path.strip_prefix('/').ok_or_else(invalid_path)?;
    if relative
        .split('/')
        .any(|part| matches!(part, "" | "." | ".."))
    {
        return Err(invalid_path());
    }
    if !Path::new(root).is_absolute() {
        return Err(capnp::Error::failed(
            "WW_ROOT requires an absolute path".into(),
        ));
    }
    Ok(Path::new(root).join(relative))
}

// Publish only the configured executable, never a directory or a general
// lookup capability. Use the guest path, independent of the epoch root CID.
fn command_export(image: &str) -> Option<String> {
    let name = image.strip_prefix("/bin/")?.strip_suffix(".wasm")?;
    (!name.is_empty() && !name.contains('/')).then(|| format!("command:{image}"))
}

struct CommandGrant {
    command: Option<String>,
    peer_id: Vec<u8>,
    executor: executor::Client,
}

impl graft::Server for CommandGrant {
    async fn graft(
        self: capnp::capability::Rc<Self>,
        _: graft::GraftParams,
        mut results: graft::GraftResults,
    ) -> capnp::Result<()> {
        let mut grant = results.get();
        grant.set_peer_id(&self.peer_id);
        let names = std::iter::once("command.executor").chain(self.command.as_deref());
        let mut extras = grant.init_extras(1 + u32::from(self.command.is_some()));
        for (index, name) in names.enumerate() {
            let mut extra = extras.reborrow().get(index as u32);
            extra.set_name(name);
            extra
                .init_cap()
                .set_as_capability(self.executor.client.clone().hook);
        }
        Ok(())
    }
}

// The authenticated vat recursively applies this method profile to capabilities
// returned by graft, spawn, and the process stream accessors.
fn command_methods() -> Result<Vec<MethodKey>, MethodCaptureError> {
    let mut methods = MethodProfile::new()
        .allow_method(Membrane::graft_request)?
        .method_keys();
    methods.extend(
        MethodProfile::new()
            .allow_method(executor::Client::spawn_request)?
            .allow_method(executor::Client::bytecode_cid_request)?
            .method_keys(),
    );
    methods.extend(
        MethodProfile::new()
            .allow_method(process::Client::stdin_request)?
            .allow_method(process::Client::stdout_request)?
            .allow_method(process::Client::stderr_request)?
            .allow_method(process::Client::wait_request)?
            .method_keys(),
    );
    methods.extend(
        MethodProfile::new()
            .allow_method(byte_stream::Client::read_request)?
            .allow_method(byte_stream::Client::write_request)?
            .allow_method(byte_stream::Client::close_request)?
            .method_keys(),
    );
    Ok(methods)
}

fn set_policy(
    mut policy: auth_capnp::authority_policy::Builder<'_>,
    key: &[u8; 32],
) -> capnp::Result<()> {
    let methods = command_methods().map_err(|e| capnp::Error::failed(e.to_string()))?;
    let mut profile = policy.reborrow().init_profiles(1).get(0);
    profile.set_name("command");
    let mut allowed = profile.init_methods(methods.len() as u32);
    for (index, method) in methods.iter().enumerate() {
        let mut output = allowed.reborrow().get(index as u32);
        output.set_interface_id(method.interface_id);
        output.set_ordinal(method.method_id);
    }
    let mut recipient = policy.init_recipients(1).get(0);
    recipient.set_verifying_key(key);
    recipient.set_profile("command");
    Ok(())
}

pub(super) async fn install(
    policy: &BootPolicy,
    peer_id: &[u8],
    runtime: system_capnp::runtime::Client,
    listener: system_capnp::vat_listener::Client,
) -> capnp::Result<()> {
    // Match the Runtime.load component limit in cell::sched::MAX_COMPONENT_BYTES.
    const MAX_BYTES: usize = 8 * 1024 * 1024;
    let file = std::fs::File::open(&policy.image).map_err(|e| {
        capnp::Error::failed(format!(
            "open WW_COMMAND_IMAGE {}: {e}",
            policy.image.display()
        ))
    })?;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_BYTES {
        return Err(capnp::Error::failed(
            "WW_COMMAND_IMAGE exceeds the 8 MiB component limit".into(),
        ));
    }
    let mut load = runtime.load_request();
    load.get().set_wasm(&bytes);
    let executor = load.send().promise.await?.get()?.get_executor()?;
    let grant: Membrane = capnp_rpc::new_client(CommandGrant {
        command: policy.command.clone(),
        peer_id: peer_id.to_vec(),
        executor,
    });
    let mut publish = listener.serve_authenticated_request();
    publish.get().set_protocol("command");
    publish
        .get()
        .init_cap()
        .set_as_capability(grant.client.hook);
    set_policy(publish.get().init_policy(), &policy.verifying_key)?;
    publish.send().promise.await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_direct_bin_commands_have_named_exports() {
        assert_eq!(
            command_export("/bin/welcome.wasm").as_deref(),
            Some("command:/bin/welcome.wasm")
        );
        for image in [
            "/boot/kernel.wasm",
            "/bin/sub/app.wasm",
            "/bin/.wasm",
            "/bin/file",
        ] {
            assert_eq!(command_export(image), None);
        }
    }

    #[test]
    fn command_image_stays_under_effective_root() {
        for path in [
            "/",
            "",
            "bin/app",
            "//bin/app",
            "/bin/../../tmp/app",
            "/./app",
            "/bin/",
        ] {
            assert!(image_path("/ipfs/example", path).is_err(), "{path}");
        }
        assert_eq!(
            image_path("/ipfs/example", "/bin/tool.wasm").unwrap(),
            Path::new("/ipfs/example/bin/tool.wasm")
        );
    }
}
