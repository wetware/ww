//! Mark the login connection closed when Cap'n Proto observes disconnect.
//! Track each login question until its incoming parameters are released.
//! A received Finish then makes the retained parameters unreadable before
//! Terminal can commit a policy reply that became ready on the same poll.

use capnp::{capability::Promise, traits::HasTypeId};
use capnp_rpc::{
    rpc_capnp::message, rpc_twoparty_capnp::Side, Connection, IncomingMessage, OutgoingMessage,
    VatNetwork,
};
use futures::io::{AsyncRead, AsyncWrite};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::{Rc, Weak},
};
use tokio_util::sync::CancellationToken;

type LoginCalls = Rc<RefCell<HashMap<u32, Weak<Cell<bool>>>>>;

pub(super) struct LoginNetwork {
    inner: Box<dyn VatNetwork<Side>>,
    closed: CancellationToken,
    login_calls: LoginCalls,
}

impl LoginNetwork {
    pub(super) fn wrap(
        stream: impl AsyncRead + AsyncWrite + 'static,
        closed: CancellationToken,
    ) -> Box<dyn VatNetwork<Side>> {
        Box::new(Self {
            inner: crate::vat_listener::server_network(stream),
            closed,
            login_calls: Rc::default(),
        })
    }

    fn observe(&self, inner: Box<dyn Connection<Side>>) -> Box<dyn Connection<Side>> {
        Box::new(LoginConnection {
            inner,
            closed: self.closed.clone(),
            login_calls: self.login_calls.clone(),
        })
    }
}

impl VatNetwork<Side> for LoginNetwork {
    fn connect(&mut self, side: Side) -> Option<Box<dyn Connection<Side>>> {
        let inner = self.inner.connect(side)?;
        Some(self.observe(inner))
    }

    fn accept(&mut self) -> Promise<Box<dyn Connection<Side>>, capnp::Error> {
        let connection = self.inner.accept();
        let closed = self.closed.clone();
        let login_calls = self.login_calls.clone();
        Promise::from_future(async move {
            Ok(Box::new(LoginConnection {
                inner: connection.await?,
                closed,
                login_calls,
            }) as Box<dyn Connection<Side>>)
        })
    }

    fn drive_until_shutdown(&mut self) -> Promise<(), capnp::Error> {
        self.inner.drive_until_shutdown()
    }
}

struct LoginConnection {
    inner: Box<dyn Connection<Side>>,
    closed: CancellationToken,
    login_calls: LoginCalls,
}

struct LoginCall {
    inner: Box<dyn IncomingMessage>,
    question_id: u32,
    cancelled: Rc<Cell<bool>>,
    login_calls: LoginCalls,
}

impl IncomingMessage for LoginCall {
    fn get_body(&self) -> capnp::Result<capnp::any_pointer::Reader<'_>> {
        if self.cancelled.get() {
            return Err(capnp::Error::disconnected("user login cancelled".into()));
        }
        self.inner.get_body()
    }
}

impl Drop for LoginCall {
    fn drop(&mut self) {
        let weak = Rc::downgrade(&self.cancelled);
        let mut calls = self.login_calls.borrow_mut();
        if calls
            .get(&self.question_id)
            .is_some_and(|registered| Weak::ptr_eq(registered, &weak))
        {
            calls.remove(&self.question_id);
        }
    }
}

impl Connection<Side> for LoginConnection {
    fn incoming_invocation_origin(&self) -> Option<capnp::private::capability::InvocationOrigin> {
        self.inner.incoming_invocation_origin()
    }
    fn get_peer_vat_id(&self) -> Side {
        self.inner.get_peer_vat_id()
    }
    fn new_outgoing_message(&mut self, words: u32) -> Box<dyn OutgoingMessage> {
        self.inner.new_outgoing_message(words)
    }
    fn receive_incoming_message(
        &mut self,
    ) -> Promise<Option<Box<dyn IncomingMessage>>, capnp::Error> {
        let incoming = self.inner.receive_incoming_message();
        let login_calls = self.login_calls.clone();
        Promise::from_future(async move {
            let Some(incoming) = incoming.await? else {
                return Ok(None);
            };
            enum Observation {
                Login(u32),
                Finish(u32),
                Other,
            }
            let observation = {
                let root = incoming.get_body()?.get_as::<message::Reader>()?;
                match root.which()? {
                    message::Call(call) => {
                        let call = call?;
                        if call.get_interface_id()
                            == authority::auth_capnp::terminal::Client::<
                                capnp::any_pointer::Owned,
                            >::TYPE_ID
                            && call.get_method_id() == 0
                        {
                            Observation::Login(call.get_question_id())
                        } else {
                            Observation::Other
                        }
                    }
                    message::Finish(finish) => Observation::Finish(finish?.get_question_id()),
                    _ => Observation::Other,
                }
            };
            match observation {
                Observation::Login(question_id)
                    if !login_calls.borrow().contains_key(&question_id) =>
                {
                    let cancelled = Rc::new(Cell::new(false));
                    login_calls
                        .borrow_mut()
                        .insert(question_id, Rc::downgrade(&cancelled));
                    Ok(Some(Box::new(LoginCall {
                        inner: incoming,
                        question_id,
                        cancelled,
                        login_calls,
                    }) as Box<dyn IncomingMessage>))
                }
                Observation::Finish(question_id) => {
                    // Cap'n Proto can poll a ready server result before its
                    // cancellation future. Publish cancellation in the
                    // message loop, before either future gets another poll.
                    if let Some(cancelled) = login_calls
                        .borrow_mut()
                        .remove(&question_id)
                        .and_then(|cancelled| cancelled.upgrade())
                    {
                        cancelled.set(true);
                    }
                    Ok(Some(incoming))
                }
                _ => Ok(Some(incoming)),
            }
        })
    }
    fn new_stream(
        &mut self,
    ) -> (
        Box<dyn capnp_rpc::FlowController>,
        Promise<(), capnp::Error>,
    ) {
        self.inner.new_stream()
    }
    fn shutdown(&mut self, result: capnp::Result<()>) -> Promise<(), capnp::Error> {
        self.closed.cancel();
        self.inner.shutdown(result)
    }
}
