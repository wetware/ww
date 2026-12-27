//! Native application dictionary and runnable least-authority demonstration.
//!
//! The dictionary state belongs to this example application. The native
//! `ww` Host is unchanged. Two ordinary P3 Cells receive the `dictionary`
//! capability through `Membrane.extras`:
//!
//! * The owner Cell receives the full `Dictionary` capability.
//! * The client Cell receives a capability wrapped by the runtime membrane
//!   allowlist for `Dictionary.lookup` and `Entry.read`. The recursive membrane
//!   wraps the `Entry` returned by `lookup`, so `Entry.update` is refused at
//!   the capability boundary.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use authority::{Epoch, EpochGuard, GraftBuilder, MembraneServer};
use dictionary::dictionary_capnp::{dictionary as dictionary_api, entry as entry_api};
use dictionary::{BASEBALL_DEFINITION, DICTIONARY_EXTRA, PITCH, PRESENTATION_DEFINITION};
use futures::FutureExt;
use membrane::{membrane_with_guarded_handoff, MethodProfile};
use tokio::sync::watch;
use ww::rpc::{encode_exports, CachePolicy, NamedCapabilities};

const DEMO_TIMEOUT: Duration = Duration::from_secs(120);

pub const EXPECTED_CLIENT_STDOUT: &str = "\
CLIENT (restricted read-only capability)
  lookup(\"pitch\") -> Entry
  Entry.read() -> A ball thrown by a pitcher to a batter.
  Entry.update(...) -> DENIED permissionDenied (Entry.update)
";

pub const EXPECTED_OWNER_STDOUT: &str = "\
OWNER (retained authority)
  lookup(\"pitch\") -> Entry
  Entry.read() -> A ball thrown by a pitcher to a batter.
  Entry.update(...) -> ALLOWED
  Entry.read() -> 2 definitions:
    - A ball thrown by a pitcher to a batter.
    - A presentation intended to persuade someone to buy or accept something.
";

pub const EXPECTED_TRANSCRIPT: &str = "\
UNTRUSTED DICTIONARY DEMONSTRATION

CLIENT (restricted read-only capability)
  lookup(\"pitch\") -> Entry
  Entry.read() -> A ball thrown by a pitcher to a batter.
  Entry.update(...) -> DENIED permissionDenied (Entry.update)

OWNER (retained authority)
  lookup(\"pitch\") -> Entry
  Entry.read() -> A ball thrown by a pitcher to a batter.
  Entry.update(...) -> ALLOWED
  Entry.read() -> 2 definitions:
    - A ball thrown by a pitcher to a batter.
    - A presentation intended to persuade someone to buy or accept something.

PASS
";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DemoEvidence {
    pub client_stdout: String,
    pub owner_stdout: String,
    pub transcript: String,
    pub updates_before_owner: usize,
    pub updates_after_owner: usize,
    pub final_definitions: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DemoFailure {
    pub stage: &'static str,
    pub diagnostic: String,
}

impl DemoFailure {
    fn new(stage: &'static str, diagnostic: impl Into<String>) -> Self {
        Self {
            stage,
            diagnostic: diagnostic.into(),
        }
    }
}

impl fmt::Display for DemoFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "FAIL {}: {}", self.stage, self.diagnostic)
    }
}

impl std::error::Error for DemoFailure {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProcessOutput {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
}

pub fn render_process_result(result: Result<DemoEvidence, DemoFailure>) -> ProcessOutput {
    match result {
        Ok(evidence) => ProcessOutput {
            stdout: evidence.transcript,
            stderr: String::new(),
            exit_code: 0,
        },
        Err(failure) => ProcessOutput {
            stdout: String::new(),
            stderr: format!("{failure}\n"),
            exit_code: 1,
        },
    }
}

fn failed(message: impl fmt::Display) -> capnp::Error {
    capnp::Error::failed(message.to_string())
}

fn capnp_text(value: capnp::text::Reader<'_>) -> capnp::Result<String> {
    value
        .to_str()
        .map(str::to_owned)
        .map_err(|error| failed(format!("invalid UTF-8 text: {error}")))
}

#[derive(Clone)]
struct DictionaryData {
    entries: Rc<RefCell<HashMap<String, Vec<String>>>>,
    updates: Rc<Cell<usize>>,
}

impl DictionaryData {
    fn new() -> Self {
        let mut entries = HashMap::new();
        entries.insert(PITCH.to_owned(), vec![BASEBALL_DEFINITION.to_owned()]);
        Self {
            entries: Rc::new(RefCell::new(entries)),
            updates: Rc::new(Cell::new(0)),
        }
    }

    fn contains(&self, word: &str) -> bool {
        self.entries.borrow().contains_key(word)
    }

    fn definitions(&self, word: &str) -> Vec<String> {
        self.entries.borrow().get(word).cloned().unwrap_or_default()
    }

    fn updates(&self) -> usize {
        self.updates.get()
    }

    fn update(&self, word: &str, definitions: Vec<String>) {
        self.updates.set(self.updates.get() + 1);
        self.entries
            .borrow_mut()
            .insert(word.to_owned(), definitions);
    }
}

struct DictionaryServer {
    data: DictionaryData,
}

impl dictionary_api::Server for DictionaryServer {
    async fn lookup(
        self: Rc<Self>,
        params: dictionary_api::LookupParams,
        mut results: dictionary_api::LookupResults,
    ) -> capnp::Result<()> {
        let word = capnp_text(params.get()?.get_word()?)?;
        if !self.data.contains(&word) {
            return Err(failed(format!("unknown dictionary word: {word}")));
        }
        let entry: entry_api::Client = capnp_rpc::new_client(EntryServer {
            data: self.data.clone(),
            word,
        });
        results.get().set_entry(entry);
        Ok(())
    }
}

struct EntryServer {
    data: DictionaryData,
    word: String,
}

impl entry_api::Server for EntryServer {
    async fn read(
        self: Rc<Self>,
        _params: entry_api::ReadParams,
        mut results: entry_api::ReadResults,
    ) -> capnp::Result<()> {
        let definitions = self.data.definitions(&self.word);
        let mut list = results.get().init_definitions(definitions.len() as u32);
        for (index, definition) in definitions.iter().enumerate() {
            list.set(index as u32, definition.as_str());
        }
        Ok(())
    }

    async fn update(
        self: Rc<Self>,
        params: entry_api::UpdateParams,
        _results: entry_api::UpdateResults,
    ) -> capnp::Result<()> {
        let definitions = params.get()?.get_definitions()?;
        let mut values = Vec::with_capacity(definitions.len() as usize);
        for definition in definitions.iter() {
            values.push(capnp_text(definition?)?);
        }
        self.data.update(&self.word, values);
        Ok(())
    }
}

fn restricted_dictionary(
    dictionary: dictionary_api::Client,
) -> capnp::Result<dictionary_api::Client> {
    let lookup = MethodProfile::<dictionary_api::Client>::new()
        .allow_method(dictionary_api::Client::lookup_request)
        .map_err(|error| failed(format!("capture Dictionary.lookup: {error}")))?;
    let read = MethodProfile::<entry_api::Client>::new()
        .allow_method(entry_api::Client::read_request)
        .map_err(|error| failed(format!("capture Entry.read: {error}")))?;
    let policy = read
        .method_keys()
        .into_iter()
        .fold(lookup.build(), |policy, key| {
            policy.allow(key.interface_id, key.method_id)
        });
    Ok(membrane_with_guarded_handoff(dictionary, Rc::new(policy)))
}

struct Extras(NamedCapabilities);

impl GraftBuilder for Extras {
    fn build(
        &self,
        _guard: &EpochGuard,
        mut builder: authority::system_capnp::membrane::graft_results::Builder<'_>,
    ) -> capnp::Result<()> {
        builder.set_peer_id(b"dictionary-demo");
        encode_exports(&self.0, builder.init_extras(self.0.len() as u32))
    }
}

async fn spawn_and_collect(
    executor: &ww::system_capnp::executor::Client,
    role: &'static str,
    capability: capnp::capability::Client,
    epoch_rx: watch::Receiver<Epoch>,
) -> Result<String, DemoFailure> {
    let extras = NamedCapabilities::try_from_pairs([(DICTIONARY_EXTRA, capability)])
        .map_err(|error| DemoFailure::new("grant", error.to_string()))?;
    let membrane = capnp_rpc::new_client(MembraneServer::new(epoch_rx, Extras(extras)));
    let mut spawn = executor.spawn_request();
    let mut args = spawn.get().init_args(2);
    args.set(0, "dictionary");
    args.set(1, role);
    spawn.get().set_membrane(membrane);
    let process = spawn
        .send()
        .promise
        .await
        .map_err(|error| DemoFailure::new(role, format!("spawn: {error}")))?
        .get()
        .map_err(|error| DemoFailure::new(role, format!("spawn reply: {error}")))?
        .get_process()
        .map_err(|error| DemoFailure::new(role, format!("process: {error}")))?;

    let stdout = process
        .stdout_request()
        .send()
        .promise
        .await
        .map_err(|error| DemoFailure::new(role, format!("stdout: {error}")))?
        .get()
        .map_err(|error| DemoFailure::new(role, format!("stdout reply: {error}")))?
        .get_stream()
        .map_err(|error| DemoFailure::new(role, format!("stdout stream: {error}")))?;

    let mut output = Vec::new();
    loop {
        let mut read = stdout.read_request();
        read.get().set_max_bytes(4096);
        let chunk = read
            .send()
            .promise
            .await
            .map_err(|error| DemoFailure::new(role, format!("read stdout: {error}")))?
            .get()
            .map_err(|error| DemoFailure::new(role, format!("read stdout reply: {error}")))?
            .get_data()
            .map_err(|error| DemoFailure::new(role, format!("stdout data: {error}")))?
            .to_vec();
        if chunk.is_empty() {
            break;
        }
        output.extend_from_slice(&chunk);
        if output.len() > 64 * 1024 {
            return Err(DemoFailure::new(role, "Cell stdout exceeded 64 KiB"));
        }
    }

    let exit_code = process
        .wait_request()
        .send()
        .promise
        .await
        .map_err(|error| DemoFailure::new(role, format!("wait: {error}")))?
        .get()
        .map_err(|error| DemoFailure::new(role, format!("wait reply: {error}")))?
        .get_exit_code();
    if exit_code != 0 {
        return Err(DemoFailure::new(
            role,
            format!("Cell exited with status {exit_code}"),
        ));
    }
    String::from_utf8(output)
        .map_err(|error| DemoFailure::new(role, format!("stdout is not UTF-8: {error}")))
}

async fn run_with_executor(
    executor: ww::system_capnp::executor::Client,
) -> Result<DemoEvidence, DemoFailure> {
    let data = DictionaryData::new();
    let full: dictionary_api::Client =
        capnp_rpc::new_client(DictionaryServer { data: data.clone() });
    let restricted = restricted_dictionary(full.clone())
        .map_err(|error| DemoFailure::new("grant", error.to_string()))?;

    let (_epoch_tx, epoch_rx) = watch::channel(Epoch::zero());
    let client_stdout =
        spawn_and_collect(&executor, "client", restricted.client, epoch_rx.clone()).await?;
    let updates_before_owner = data.updates();
    if updates_before_owner != 0 {
        return Err(DemoFailure::new(
            "boundary",
            "denied client update reached the dictionary server",
        ));
    }
    let owner_stdout = spawn_and_collect(&executor, "owner", full.client, epoch_rx.clone()).await?;
    let updates_after_owner = data.updates();
    let final_definitions = data.definitions(PITCH);

    if client_stdout != EXPECTED_CLIENT_STDOUT {
        return Err(DemoFailure::new(
            "client",
            format!("unexpected client output: {client_stdout:?}"),
        ));
    }
    if owner_stdout != EXPECTED_OWNER_STDOUT {
        return Err(DemoFailure::new(
            "owner",
            format!("unexpected owner output: {owner_stdout:?}"),
        ));
    }
    if updates_after_owner != 1 {
        return Err(DemoFailure::new(
            "state",
            format!("expected one dictionary update, observed {updates_after_owner}"),
        ));
    }
    let expected_definitions = vec![
        BASEBALL_DEFINITION.to_owned(),
        PRESENTATION_DEFINITION.to_owned(),
    ];
    if final_definitions != expected_definitions {
        return Err(DemoFailure::new(
            "state",
            format!("unexpected final definitions: {final_definitions:?}"),
        ));
    }

    let transcript =
        format!("UNTRUSTED DICTIONARY DEMONSTRATION\n\n{client_stdout}\n{owner_stdout}\nPASS\n");
    if transcript != EXPECTED_TRANSCRIPT {
        return Err(DemoFailure::new(
            "transcript",
            "assembled transcript differs from expected transcript",
        ));
    }
    Ok(DemoEvidence {
        client_stdout,
        owner_stdout,
        transcript,
        updates_before_owner,
        updates_after_owner,
        final_definitions,
    })
}

fn wasm_artifact_path() -> Result<PathBuf, DemoFailure> {
    if let Some(path) = std::env::var_os("DICTIONARY_WASM") {
        return Ok(PathBuf::from(path));
    }
    Ok(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("bin/dictionary.wasm"))
}

pub async fn run_dictionary_demo() -> Result<DemoEvidence, DemoFailure> {
    let artifact = wasm_artifact_path()?;
    let wasm = std::fs::read(&artifact).map_err(|error| {
        DemoFailure::new(
            "build",
            format!(
                "cannot read {}: {error}; run `make dictionary`",
                artifact.display()
            ),
        )
    })?;

    let (filesystem, resources) = cache::HostFsOwner::start(
        tokio::runtime::Handle::current(),
        cache::HostLimits::default(),
    )
    .map_err(|error| DemoFailure::new("setup", error.to_string()))?;
    let (_shutdown, shutdown_rx) = watch::channel(());
    let pool = ww::services::ExecutorPool::new(1, shutdown_rx, resources.clone());

    let exercise = async {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let runtime = ww::launcher::create_runtime_client(
                    false,
                    EpochGuard::fixed(Epoch::zero()),
                    pool.runtime_engine(),
                    None,
                    CachePolicy::Isolated,
                    resources,
                );
                let mut load = runtime.load_request();
                load.get().init_executable().set_bytecode(&wasm);
                let response =
                    load.send().promise.await.map_err(|error| {
                        DemoFailure::new("load", format!("runtime.load: {error}"))
                    })?;
                let executor = ww::cell::executable::loaded_bytecode(
                    &wasm,
                    response.get().map_err(|error| {
                        DemoFailure::new("load", format!("load reply: {error}"))
                    })?,
                )
                .map_err(|error| DemoFailure::new("load", format!("loaded bytecode: {error}")))?;
                run_with_executor(executor).await
            })
            .await
    };

    let outcome = std::panic::AssertUnwindSafe(tokio::time::timeout(DEMO_TIMEOUT, exercise))
        .catch_unwind()
        .await;
    pool.shutdown_and_join().await;
    let cleanup = filesystem.shutdown().await;
    let result = match outcome {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err(DemoFailure::new(
            "timeout",
            "dictionary demonstration timed out",
        )),
        Err(panic) => std::panic::resume_unwind(panic),
    };
    cleanup.map_err(|error| DemoFailure::new("cleanup", error.to_string()))?;
    result
}
