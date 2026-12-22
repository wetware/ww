use std::{cell::Cell, rc::Rc};

use crate::result_capnp::result_sink;
pub(crate) const JOB_TOKEN: &str = "00112233445566778899aabbccddeeff";

fn failed(error: impl std::fmt::Display) -> capnp::Error {
    capnp::Error::failed(error.to_string())
}

pub(crate) struct JobResult {
    pub(crate) token: Vec<u8>,
    pub(crate) calls: Rc<Cell<usize>>,
}

impl result_sink::Server for JobResult {
    async fn submit(
        self: Rc<Self>,
        params: result_sink::SubmitParams,
        _: result_sink::SubmitResults,
    ) -> capnp::Result<()> {
        self.calls.set(self.calls.get() + 1);
        let params = params.get()?;
        if self.calls.get() != 1 || params.get_token()? != self.token || params.get_value() != 78 {
            return Err(failed(format!(
                "unexpected result submission: count={}, token_matches={}, value={}",
                self.calls.get(),
                params.get_token()? == self.token,
                params.get_value()
            )));
        }
        Ok(())
    }

    async fn unrelated(
        self: Rc<Self>,
        _: result_sink::UnrelatedParams,
        _: result_sink::UnrelatedResults,
    ) -> capnp::Result<()> {
        Ok(())
    }
}
