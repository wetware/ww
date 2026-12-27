#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

//! Ordinary Wetware Cells for the untrusted dictionary demonstration.
//!
//! The same component runs as `owner` or `client`, selected by argv[1]. The
//! host fixture supplies the application dictionary capability through
//! `Membrane.extras["dictionary"]`. The owner receives the full capability.
//! The client receives a capability attenuated by the runtime membrane to
//! allow `Dictionary.lookup` and `Entry.read` only.

#[allow(dead_code, clippy::extra_unused_type_parameters)]
pub mod dictionary_capnp {
    include!(concat!(env!("OUT_DIR"), "/dictionary_capnp.rs"));
}

use std::io::Write;

use system::system_capnp::membrane::Client as Membrane;

pub const DICTIONARY_EXTRA: &str = "dictionary";
pub const PITCH: &str = "pitch";
pub const BASEBALL_DEFINITION: &str = "A ball thrown by a pitcher to a batter.";
pub const PRESENTATION_DEFINITION: &str =
    "A presentation intended to persuade someone to buy or accept something.";

fn failed(message: impl std::fmt::Display) -> capnp::Error {
    capnp::Error::failed(message.to_string())
}

fn emit(lines: &[String]) -> capnp::Result<()> {
    let mut stdout = std::io::stdout();
    for line in lines {
        stdout.write_all(line.as_bytes()).map_err(failed)?;
        stdout.write_all(b"\n").map_err(failed)?;
    }
    stdout.flush().map_err(failed)
}

async fn dictionary_from(
    membrane: Membrane,
) -> capnp::Result<dictionary_capnp::dictionary::Client> {
    let response = membrane.graft_request().send().promise.await?;
    let graft = response.get()?;
    if graft.has_stat()
        || graft.has_network()
        || graft.has_routing()
        || graft.has_runtime()
        || graft.has_authority()
        || graft.has_identity()
    {
        return Err(failed(
            "dictionary Cell received unexpected platform capability",
        ));
    }
    let extras = graft.get_extras()?;
    if extras.len() != 1 {
        return Err(failed(format!(
            "expected one capability extra, got {}",
            extras.len()
        )));
    }
    system::get_extra(&extras, DICTIONARY_EXTRA).map_err(Into::into)
}

async fn lookup(
    dictionary: &dictionary_capnp::dictionary::Client,
    word: &str,
) -> capnp::Result<dictionary_capnp::entry::Client> {
    let mut request = dictionary.lookup_request();
    request.get().set_word(word);
    let response = request.send().promise.await?;
    response.get()?.get_entry()
}

async fn read_entry(entry: &dictionary_capnp::entry::Client) -> capnp::Result<Vec<String>> {
    let response = entry.read_request().send().promise.await?;
    let definitions = response.get()?.get_definitions()?;
    let mut values = Vec::with_capacity(definitions.len() as usize);
    for definition in definitions.iter() {
        let definition = definition?;
        values.push(
            definition
                .to_str()
                .map_err(|error| failed(format!("invalid UTF-8 definition: {error}")))?
                .to_owned(),
        );
    }
    Ok(values)
}

async fn update_entry(
    entry: &dictionary_capnp::entry::Client,
    definitions: &[&str],
) -> capnp::Result<()> {
    let mut request = entry.update_request();
    let mut list = request.get().init_definitions(definitions.len() as u32);
    for (index, definition) in definitions.iter().enumerate() {
        list.set(index as u32, *definition);
    }
    request.send().promise.await?;
    Ok(())
}

fn push_read(lines: &mut Vec<String>, definitions: &[String]) {
    if let [definition] = definitions {
        lines.push(format!("  Entry.read() -> {definition}"));
        return;
    }
    lines.push(format!(
        "  Entry.read() -> {} definitions:",
        definitions.len()
    ));
    for definition in definitions {
        lines.push(format!("    - {definition}"));
    }
}

async fn run_client(dictionary: dictionary_capnp::dictionary::Client) -> capnp::Result<()> {
    let entry = lookup(&dictionary, PITCH).await?;
    let definitions = read_entry(&entry).await?;
    if definitions != [BASEBALL_DEFINITION] {
        return Err(failed(format!(
            "unexpected initial pitch definitions: {definitions:?}"
        )));
    }

    let attempted = [PRESENTATION_DEFINITION];
    let error = match update_entry(&entry, &attempted).await {
        Ok(()) => return Err(failed("read-only client updated pitch")),
        Err(error) => error,
    };
    if membrane::call_failure_code(&error) != Some(membrane::CallFailureCode::PermissionDenied) {
        return Err(failed(format!("expected capability denial, got: {error}")));
    }
    let update_key = membrane::MethodProfile::<dictionary_capnp::entry::Client>::new()
        .allow_method(dictionary_capnp::entry::Client::update_request)
        .map_err(|error| failed(format!("capture Entry.update: {error}")))?
        .method_keys()
        .into_iter()
        .next()
        .ok_or_else(|| failed("Entry.update method key missing"))?;
    match membrane::denied_method_key(&error) {
        Some((interface_id, method_id))
            if interface_id == update_key.interface_id && method_id == update_key.method_id => {}
        other => {
            return Err(failed(format!(
                "unexpected denied method key {other:?}; expected ({:#x}, {})",
                update_key.interface_id, update_key.method_id
            )))
        }
    }

    let mut lines = vec![
        "CLIENT (restricted read-only capability)".to_owned(),
        format!("  lookup(\"{PITCH}\") -> Entry"),
    ];
    push_read(&mut lines, &definitions);
    lines.push("  Entry.update(...) -> DENIED permissionDenied (Entry.update)".to_owned());
    emit(&lines)
}

async fn run_owner(dictionary: dictionary_capnp::dictionary::Client) -> capnp::Result<()> {
    let entry = lookup(&dictionary, PITCH).await?;
    let original = read_entry(&entry).await?;
    if original != [BASEBALL_DEFINITION] {
        return Err(failed(format!(
            "owner read back unexpected definitions: {original:?}"
        )));
    }

    let mut lines = vec![
        "OWNER (retained authority)".to_owned(),
        format!("  lookup(\"{PITCH}\") -> Entry"),
    ];
    push_read(&mut lines, &original);

    let updated = [BASEBALL_DEFINITION, PRESENTATION_DEFINITION];
    update_entry(&entry, &updated).await?;
    lines.push("  Entry.update(...) -> ALLOWED".to_owned());

    let current = read_entry(&entry).await?;
    if current != updated {
        return Err(failed(format!(
            "owner read back unexpected updated definitions: {current:?}"
        )));
    }
    push_read(&mut lines, &current);
    emit(&lines)
}

async fn run_role(membrane: Membrane, role: &str) -> capnp::Result<()> {
    let dictionary = dictionary_from(membrane).await?;
    match role {
        "client" => run_client(dictionary).await,
        "owner" => run_owner(dictionary).await,
        other => Err(failed(format!("unknown dictionary Cell role: {other}"))),
    }
}

struct DictionaryCell;

impl system::Guest for DictionaryCell {
    async fn run() -> Result<(), ()> {
        let role = std::env::args().nth(1).unwrap_or_default();
        let result =
            system::run(move |membrane: Membrane| async move { run_role(membrane, &role).await })
                .await;
        result.map_err(|error| eprintln!("dictionary cell failed: {error}"))
    }
}

#[cfg(target_arch = "wasm32")]
system::export!(DictionaryCell);
