use std::{cell::Cell, io::Write};

use membrane::{call_failure_code, CallFailureCode};
use system::{system_capnp::membrane::Client as Membrane, ExtraError, Guest};

use crate::{result_capnp::result_sink, RESULT_SINK};

struct Worker;

async fn run_job(membrane: Membrane) -> capnp::Result<i32> {
    let token = std::env::args()
        .nth(1)
        .ok_or_else(|| capnp::Error::failed("missing job token".into()))?;
    let token = hex::decode(token).map_err(|error| capnp::Error::failed(error.to_string()))?;
    let response = membrane
        .graft_request()
        .send()
        .promise
        .await
        .map_err(|error| capnp::Error::failed(format!("worker Membrane.graft: {error}")))?;
    let grant = response.get()?;
    if grant.has_runtime()
        || grant.has_identity()
        || grant.has_network()
        || grant.has_routing()
        || grant.has_authority()
        || grant.has_stat()
    {
        return Err(capnp::Error::failed(
            "worker received a platform capability".into(),
        ));
    }
    let sink: result_sink::Client = match system::get_extra(&grant.get_extras()?, RESULT_SINK) {
        Ok(sink) => sink,
        Err(ExtraError::NotFound { .. }) => {
            println!("callback capability absent");
            std::io::stdout().flush()?;
            return Ok(38);
        }
        Err(error) => return Err(error.into()),
    };

    match sink.unrelated_request().send().promise.await {
        Err(error) if call_failure_code(&error) == Some(CallFailureCode::PermissionDenied) => {}
        Err(error) => {
            return Err(capnp::Error::failed(format!(
                "ResultSink.unrelated: {error}"
            )))
        }
        Ok(_) => {
            return Err(capnp::Error::failed(
                "ResultSink.unrelated unexpectedly succeeded".into(),
            ))
        }
    }

    let result: u64 = (1..=12_u64).sum();
    let mut submit = sink.submit_request();
    submit.get().set_token(&token);
    submit.get().set_value(result);
    submit
        .send()
        .promise
        .await
        .map_err(|error| capnp::Error::failed(format!("ResultSink.submit: {error}")))?;
    println!("callback result={result}");
    std::io::stdout().flush()?;
    Ok(37)
}

impl Guest for Worker {
    async fn run() -> Result<(), ()> {
        let exit = Cell::new(1);
        let status = system::run(|membrane| async {
            exit.set(run_job(membrane).await?);
            Ok(())
        })
        .await;
        if let Err(error) = status {
            println!("callback worker: {error}");
            return Err(());
        }
        std::process::exit(exit.into_inner());
    }
}

system::export!(Worker);
