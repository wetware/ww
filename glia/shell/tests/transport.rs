//! Recording consumer at the Process stream boundary. No evaluation.
#![cfg(feature = "session")]

use glia_shell::transport::{
    Action, Candidate, Change, Client, CompletionReply, Control, Endpoint, Event, Fault,
    FinishError, FRAME_BYTES, GRACE, PROTOCOL_VERSION, SOURCE_BYTES,
};
use glia_shell::{Mode, Outcome, PasteFraming, Shell, Submission};
use std::num::NonZeroU64;
use std::time::Instant;

#[cfg(unix)]
#[path = "transport/pty.rs"]
mod pty;

struct Pair {
    client: Client,
    cell: Endpoint,
}

impl Pair {
    fn new(framing: PasteFraming) -> Self {
        let id = NonZeroU64::new(1).unwrap();
        let mut pair = Self {
            client: Client::new(id, framing),
            cell: Endpoint::new(id),
        };
        assert!(pair.send().is_none());
        assert_eq!(pair.recv(), [Event::Ready]);
        pair
    }
    fn reliable() -> Self {
        Self::new(PasteFraming::Reliable)
    }
    fn send(&mut self) -> Option<Submission> {
        let mut first = None;
        while let Some(bytes) = self.client.next_write().unwrap() {
            for mut part in bytes.chunks(13) {
                if let Some(sub) = self.cell.receive(&mut part).unwrap() {
                    assert!(first.replace(sub).is_none());
                }
                assert!(part.is_empty());
            }
        }
        first
    }
    fn recv(&mut self) -> Vec<Event> {
        let mut bytes = Vec::new();
        while let Some(frame) = self.cell.next_write().unwrap() {
            bytes.extend(frame);
        }
        let mut input = bytes.as_slice();
        let mut events = vec![];
        while !input.is_empty() {
            if let Some(e) = self.client.receive(&mut input).unwrap() {
                events.push(e)
            }
        }
        events
    }
    fn action(&mut self, a: Action<'_>) -> Event {
        self.client.request(a).unwrap();
        assert!(self.send().is_none());
        let [event] = self
            .recv()
            .try_into()
            .unwrap_or_else(|_| panic!("expected one event"));
        event
    }
    fn edit(&mut self, text: &str) {
        assert_eq!(
            self.action(Action::Edit { range: 0..0, text }),
            Event::Draft(Change::Applied)
        );
    }
    fn begin(&mut self, text: &str) -> Submission {
        self.edit(text);
        self.client.request(Action::Submit).unwrap();
        let s = self.send().unwrap();
        assert_eq!(s.source(), text);
        assert_eq!(self.recv(), [Event::Pending(s.ticket().revision())]);
        s
    }
}

#[test]
fn edit_reject_correct_and_close_one_session() {
    let mut p = Pair::reliable();
    p.edit("1 ) +");
    let Event::Error { span, message } = p.action(Action::Enter(5)) else {
        panic!()
    };
    assert_eq!(span, 2..3);
    assert!(!message.is_empty());
    assert_eq!(
        p.action(Action::Edit {
            range: 2..5,
            text: "+"
        }),
        Event::Draft(Change::Applied)
    );
    assert_eq!(
        p.action(Action::Enter(3)),
        Event::Draft(Change::InsertNewline)
    );
    assert_eq!(p.client.mode(), Mode::Multiline);
    p.action(Action::Edit {
        range: 4..4,
        text: "2",
    });
    p.client.request(Action::Submit).unwrap();
    let s = p.send().unwrap();
    assert_eq!(s.source(), "1 +\n2");
    p.cell.finish(s, Outcome::Rejected).unwrap();
    assert_eq!(
        p.recv(),
        [Event::Pending(1), Event::Finished(1, Outcome::Rejected)]
    );
    p.client.request(Action::Submit).unwrap();
    let s = p.send().unwrap();
    assert_eq!(s.source(), "1 +\n2");
    p.cell.finish(s, Outcome::Consumed).unwrap();
    assert_eq!(
        p.recv(),
        [Event::Pending(2), Event::Finished(2, Outcome::Consumed)]
    );
    assert_eq!(
        p.action(Action::Paste {
            range: 0..0,
            text: "1 +\n2"
        }),
        Event::Draft(Change::Applied)
    );
    assert_eq!(p.client.mode(), Mode::Multiline);
    assert_eq!(p.action(Action::Eof(0)), Event::Draft(Change::Applied));
    assert_eq!(p.action(Action::Close), Event::Closed);
    assert_eq!(p.client.eof(), Ok(()));
    assert_eq!(p.cell.eof(), Ok(()));
}

#[test]
fn paste_is_atomic_across_utf8_splits_and_never_implicitly_submits() {
    let mut p = Pair::reliable();
    let pasted = format!("{}λ\x1bs\r\n\x03\x04", " ".repeat(FRAME_BYTES - 1));
    assert_eq!(
        p.action(Action::Paste {
            range: 0..0,
            text: &pasted
        }),
        Event::Draft(Change::Applied)
    );
    assert_eq!(
        p.action(Action::Enter(pasted.len())),
        Event::Draft(Change::InsertNewline)
    );
    assert!(matches!(p.action(Action::Submit), Event::Error { .. }));
    let t = Instant::now();
    assert_eq!(p.client.interrupt(t), Control::Deadline(t + GRACE));
    assert!(p.send().is_none());
    assert_eq!(p.recv(), [Event::Discarded]);
    let text = format!("x{}", " ".repeat(SOURCE_BYTES - 1));
    p.action(Action::Paste {
        range: 0..0,
        text: &text,
    });
    p.client.request(Action::Submit).unwrap();
    let s = p.send().unwrap();
    assert_eq!(s.source(), text);
    p.cell.finish(s, Outcome::Consumed).unwrap();
    p.recv();
    assert_eq!(
        p.action(Action::Paste {
            range: 0..0,
            text: &text
        }),
        Event::Draft(Change::Applied)
    );
}

#[test]
fn an_interrupt_discards_uncommitted_paste_and_unsent_enter() {
    for fragments in 0..=3 {
        let mut p = Pair::reliable();
        p.edit("1");
        p.client
            .request(Action::Paste {
                range: 1..1,
                text: &" ".repeat(2 * FRAME_BYTES),
            })
            .unwrap();
        for _ in 0..fragments {
            let frame = p.client.next_write().unwrap().unwrap();
            assert!(p.cell.receive(&mut frame.as_slice()).unwrap().is_none());
        }
        assert!(matches!(
            p.client.interrupt(Instant::now()),
            Control::Deadline(_)
        ));
        assert!(p.send().is_none());
        assert_eq!(p.recv(), [Event::Discarded]);
        p.edit("2");
        p.client.request(Action::Enter(1)).unwrap();
        assert!(matches!(
            p.client.interrupt(Instant::now()),
            Control::Deadline(_)
        ));
        assert!(p.send().is_none());
        assert_eq!(p.recv(), [Event::Discarded]);
        assert_eq!(p.action(Action::Eof(0)), Event::Closed);
    }
}

#[test]
fn lost_framing_survives_interrupt_before_or_after_downgrade_delivery() {
    for sent in [true, false] {
        let mut p = Pair::reliable();
        p.client.request(Action::Explicit).unwrap();
        if sent {
            assert!(p.send().is_none());
        }
        assert!(matches!(
            p.client.interrupt(Instant::now()),
            Control::Deadline(_)
        ));
        assert!(p.send().is_none());
        assert_eq!(p.recv(), [Event::Discarded]);
        p.edit("x");
        assert_eq!(
            p.action(Action::Enter(1)),
            Event::Draft(Change::InsertNewline)
        );
    }
    let mut p = Pair::reliable();
    p.edit("1");
    assert_eq!(
        p.client.request(Action::Paste {
            range: 1..1,
            text: &" ".repeat(SOURCE_BYTES + 1)
        }),
        Err(Fault::Oversize)
    );
    assert_eq!(p.client.request(Action::Enter(1)), Err(Fault::Busy));
    assert!(p.send().is_none());
    p.recv();
    assert_eq!(
        p.action(Action::Enter(1)),
        Event::Draft(Change::InsertNewline)
    );
}

#[test]
fn receipt_alone_cannot_end_interruption_or_allow_next_work() {
    let mut p = Pair::reliable();
    let s = p.begin("let x = 21");
    let t = Instant::now();
    assert_eq!(p.client.interrupt(t), Control::Deadline(t + GRACE));
    assert!(p.send().is_none());
    assert_eq!(p.recv(), [Event::Cancelling(1)]);
    assert_eq!(p.cell.cancellation(), Some(s.ticket()));
    assert_eq!(p.cell.cancellation(), None);
    assert_eq!(p.client.request(Action::Submit), Err(Fault::Busy));
    assert_eq!(p.client.control(t), Control::Deadline(t + GRACE));
    p.cell.finish(s, Outcome::CancelledBeforeStart).unwrap();
    assert_eq!(
        p.recv(),
        [Event::Finished(1, Outcome::CancelledBeforeStart)]
    );
    assert_eq!(p.client.control(t + GRACE), Control::Continue);
    assert_eq!(p.begin("x").ticket().revision(), 2);
}

#[test]
fn interrupt_crossing_pending_or_finish_settles_once() {
    for completed in [false, true] {
        let mut p = Pair::reliable();
        p.edit("1");
        p.client.request(Action::Enter(1)).unwrap();
        let s = p.send().unwrap();
        let ticket = s.ticket();
        assert!(matches!(
            p.client.interrupt(Instant::now()),
            Control::Deadline(_)
        ));
        let mut expected = vec![Event::Pending(1)];
        if !completed {
            assert!(p.send().is_none());
            assert_eq!(p.cell.cancellation(), Some(ticket));
            expected.push(Event::Cancelling(1));
        }
        p.cell.finish(s, Outcome::Consumed).unwrap();
        if completed {
            assert!(p.send().is_none());
        }
        expected.push(Event::Finished(1, Outcome::Consumed));
        assert_eq!(p.recv(), expected);
        assert_eq!(p.cell.cancellation(), None);
        assert_eq!(
            p.action(Action::Paste {
                range: 0..0,
                text: "1"
            }),
            Event::Draft(Change::Applied)
        );
    }
}

#[test]
fn foreign_or_premature_finish_returns_the_same_submission() {
    let (mut a, mut b) = (Pair::reliable(), Pair::reliable());
    let first = a.begin("1");
    let second = b.begin("2");
    let Err(FinishError::Refused(first)) = b.cell.finish(first, Outcome::Consumed) else {
        panic!()
    };
    let Err(FinishError::Refused(first)) = a.cell.finish(first, Outcome::CancelledBeforeStart)
    else {
        panic!()
    };
    a.cell.finish(first, Outcome::Consumed).unwrap();
    b.cell.finish(second, Outcome::Consumed).unwrap();
    assert_eq!(a.recv(), b.recv());
    assert_eq!(
        a.action(Action::Paste {
            range: 0..0,
            text: "1"
        }),
        Event::Draft(Change::Applied)
    );
    assert_eq!(
        b.action(Action::Paste {
            range: 0..0,
            text: "2"
        }),
        Event::Draft(Change::Applied)
    );
}

#[test]
fn disconnect_and_partial_eof_are_terminal() {
    for n in [0, 1, 31, 32] {
        let id = NonZeroU64::new(5).unwrap();
        let mut c = Client::new(id, PasteFraming::Reliable);
        let mut e = Endpoint::new(id);
        let bytes = c.next_write().unwrap().unwrap();
        assert!(e.receive(&mut &bytes[..n]).unwrap().is_none());
        assert_eq!(
            e.eof(),
            Err(if n == 0 {
                Fault::Disconnected
            } else {
                Fault::Truncated
            })
        );
        assert_eq!(
            e.receive(&mut bytes.as_slice()).unwrap_err(),
            Fault::Disconnected
        );
    }
    let mut p = Pair::reliable();
    let s = p.begin("1");
    p.cell.disconnect();
    assert_eq!(p.cell.cancellation(), Some(s.ticket()));
    assert!(p.cell.finish(s, Outcome::Consumed).is_err());
    assert_eq!(p.client.eof(), Err(Fault::Disconnected));
    assert_eq!(p.client.control(Instant::now()), Control::Terminate);
}
#[test]
fn malformed_edits_and_inconsistent_paste_sizes_fail_closed() {
    for (offset, byte) in [
        (40, 0xff), // malformed UTF-8
        (27, 1),    // stale draft revision
        (31, 7),    // unexpected ticket
        (35, 2),    // reversed range
        (3, 8),     // Submit carrying an edit body
    ] {
        let mut p = Pair::reliable();
        p.edit("1");
        p.client
            .request(Action::Edit {
                range: 1..1,
                text: "2",
            })
            .unwrap();
        let mut frame = p.client.next_write().unwrap().unwrap();
        frame[offset] = byte;
        assert_eq!(
            p.cell.receive(&mut frame.as_slice()).unwrap_err(),
            Fault::Protocol
        );
        assert!(p.cell.is_closed());
        assert_eq!(p.cell.next_write(), Ok(None));
        assert_eq!(p.cell.eof(), Err(Fault::Disconnected));
    }
    for total in [1, 3, SOURCE_BYTES + 1] {
        let mut p = Pair::reliable();
        p.client
            .request(Action::Paste {
                range: 0..0,
                text: "22",
            })
            .unwrap();
        let mut start = p.client.next_write().unwrap().unwrap();
        start[40..44].copy_from_slice(&(total as u32).to_be_bytes());
        let first = p.cell.receive(&mut start.as_slice());
        if total > SOURCE_BYTES {
            assert_eq!(first.unwrap_err(), Fault::Oversize);
        } else {
            assert!(first.unwrap().is_none());
            let end = p.client.next_write().unwrap().unwrap();
            assert!(p.cell.receive(&mut end.as_slice()).is_err());
        }
        assert!(p.cell.is_closed());
    }
}

#[test]
fn cancellation_can_expire_before_delivery_or_after_receipt() {
    for ack in [false, true] {
        let mut p = Pair::reliable();
        let held = p.begin("x");
        let t = Instant::now();
        if ack {
            assert_eq!(p.client.interrupt(t), Control::Deadline(t + GRACE));
            assert!(p.send().is_none());
            assert_eq!(p.recv(), [Event::Cancelling(1)]);
            assert_eq!(p.client.control(t + GRACE), Control::Terminate);
        } else {
            assert_eq!(p.client.interrupt(t - GRACE), Control::Terminate);
        }
        assert_eq!(p.client.next_write(), Err(Fault::Disconnected));
        p.cell.disconnect();
        assert_eq!(p.cell.cancellation(), Some(held.ticket()));
        assert_eq!(p.cell.cancellation(), None);
    }
}
#[test]
fn cancel_during_a_partial_frame_finishes_only_the_in_flight_bytes() {
    let mut p = Pair::reliable();
    let text = "x".repeat(FRAME_BYTES + 1);
    p.client
        .request(Action::Paste {
            range: 0..0,
            text: &text,
        })
        .unwrap();
    let start = p.client.next_write().unwrap().unwrap();
    assert!(p.cell.receive(&mut start.as_slice()).unwrap().is_none());
    let chunk = p.client.next_write().unwrap().unwrap();
    let (mut prefix, mut suffix) = chunk.split_at(1024);
    assert!(p.cell.receive(&mut prefix).unwrap().is_none());
    assert!(matches!(
        p.client.interrupt(Instant::now()),
        Control::Deadline(_)
    ));
    // A pump may complete a known suffix. It must not resend the first 1024 bytes.
    assert!(p.cell.receive(&mut suffix).unwrap().is_none());
    assert!(p.send().is_none());
    assert_eq!(p.recv(), [Event::Discarded]);
    assert_eq!(p.action(Action::Eof(0)), Event::Closed);
}

#[test]
fn second_interrupt_after_receipt_terminates_without_a_second_frame() {
    let mut p = Pair::reliable();
    let held = p.begin("x");
    assert!(matches!(
        p.client.interrupt(Instant::now()),
        Control::Deadline(_)
    ));
    assert!(p.send().is_none());
    assert_eq!(p.recv(), [Event::Cancelling(1)]);
    assert_eq!(p.cell.cancellation(), Some(held.ticket()));
    assert_eq!(p.client.interrupt(Instant::now()), Control::Terminate);
    assert_eq!(p.client.next_write(), Err(Fault::Disconnected));
    p.cell.finish(held, Outcome::Consumed).unwrap();
    let late = p.cell.next_write().unwrap().unwrap();
    assert_eq!(
        p.client.receive(&mut late.as_slice()),
        Err(Fault::Disconnected)
    );
    assert!(!p.client.editing());
    p.cell.disconnect();
    assert_eq!(p.cell.cancellation(), None);
}

// Hand-built frames for bounds and stray-reply probes. Pair connections are
// id 1; completion frames carry no ticket.

fn raw_frame(tag: u8, sequence: u64, revision: u32, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::new();
    frame.extend_from_slice(&[b'G', b'S', PROTOCOL_VERSION]);
    frame.push(tag);
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    frame.extend_from_slice(&1u64.to_be_bytes());
    frame.extend_from_slice(&sequence.to_be_bytes());
    frame.extend_from_slice(&revision.to_be_bytes());
    frame.extend_from_slice(&0u32.to_be_bytes());
    frame.extend_from_slice(payload);
    frame
}

fn frame_sequence(frame: &[u8]) -> u64 {
    u64::from_be_bytes(frame[16..24].try_into().unwrap())
}

fn complete_payload(at: u32, query: u32) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&at.to_be_bytes());
    payload.extend_from_slice(&query.to_be_bytes());
    payload
}

fn candidates_payload(query: u32, start: u32, end: u32, count: u16) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&query.to_be_bytes());
    payload.extend_from_slice(&start.to_be_bytes());
    payload.extend_from_slice(&end.to_be_bytes());
    payload.push(0);
    payload.extend_from_slice(&count.to_be_bytes());
    payload
}

/// Feed one Edit to the Cell and return its sequence number, draining the
/// Draft acknowledgement so the session is idle for the probe.
fn edit_and_sequence(p: &mut Pair) -> u64 {
    p.client
        .request(Action::Edit {
            range: 0..0,
            text: "let val",
        })
        .unwrap();
    let frame = p.client.next_write().unwrap().unwrap();
    let sequence = frame_sequence(&frame);
    assert!(p.cell.receive(&mut frame.as_slice()).unwrap().is_none());
    assert!(p.cell.next_write().unwrap().is_some());
    sequence
}

#[test]
fn completion_round_trips_without_disturbing_submissions() {
    let mut p = Pair::reliable();
    p.edit("let val");
    assert!(p
        .client
        .request(Action::Complete { at: 7, query: 1 })
        .is_ok());
    assert!(p.send().is_none());
    assert!(p.recv().is_empty());
    let (at, query) = p.cell.take_completion().expect("pending completion");
    assert_eq!((at, query), (7, 1));
    p.cell
        .respond_completion(
            1,
            CompletionReply {
                range: 4..7,
                candidates: vec![
                    Candidate {
                        name: "value".into(),
                        function: false,
                        arity: 0,
                    },
                    Candidate {
                        name: "value_count".into(),
                        function: true,
                        arity: 1,
                    },
                ],
                truncated: false,
            },
        )
        .unwrap();
    let events = p.recv();
    let [Event::Candidates {
        query: 1,
        range,
        candidates,
        truncated,
    }] = events.as_slice()
    else {
        panic!("expected one completion event, got {events:?}");
    };
    assert_eq!(range, &(4..7));
    assert!(!truncated);
    assert_eq!(candidates.len(), 2);

    // The query advances only the wire action revision, never a ticket or
    // an evaluation: the next real submission is still the session's first.
    p.client
        .request(Action::Edit {
            range: 4..7,
            text: "value = 21",
        })
        .unwrap();
    assert!(p.send().is_none());
    assert_eq!(p.recv(), [Event::Draft(Change::Applied)]);
    p.client.request(Action::Submit).unwrap();
    let submission = p.send().expect("submission after completion");
    assert_eq!(submission.ticket().revision(), 1);
}

#[test]
fn completion_flow_control_keeps_one_outstanding_query() {
    let mut p = Pair::reliable();
    p.edit("let val");
    p.client
        .request(Action::Complete { at: 7, query: 1 })
        .unwrap();
    assert!(p.send().is_none());
    // The pending query owns the request slot: another query or edit is
    // Busy, never queued behind it.
    assert!(matches!(
        p.client.request(Action::Complete { at: 7, query: 2 }),
        Err(Fault::Busy)
    ));
    assert!(matches!(
        p.client.request(Action::Edit {
            range: 0..0,
            text: "x"
        }),
        Err(Fault::Busy)
    ));

    // Answering the pending query releases the slot.
    let (at, query) = p.cell.take_completion().expect("pending completion");
    assert_eq!((at, query), (7, 1));
    p.cell
        .respond_completion(
            1,
            CompletionReply {
                range: 4..7,
                candidates: vec![],
                truncated: false,
            },
        )
        .unwrap();
    assert!(matches!(
        p.recv().as_slice(),
        [Event::Candidates { query: 1, .. }]
    ));
    assert!(p.client.editing());
}

#[test]
fn a_mismatched_completion_reply_fails_closed() {
    let mut p = Pair::reliable();
    p.edit("let val");
    p.client
        .request(Action::Complete { at: 7, query: 1 })
        .unwrap();
    p.send();
    p.cell.take_completion().expect("pending completion");
    // A reply that does not match the pending query — a stale or foreign
    // candidate stream — is a protocol violation, never applied.
    p.cell
        .respond_completion(
            2,
            CompletionReply {
                range: 4..7,
                candidates: vec![Candidate {
                    name: "stale".into(),
                    function: false,
                    arity: 0,
                }],
                truncated: false,
            },
        )
        .unwrap();
    let mut bytes = Vec::new();
    while let Some(frame) = p.cell.next_write().unwrap() {
        bytes.extend(frame);
    }
    let mut input = bytes.as_slice();
    assert!(matches!(p.client.receive(&mut input), Err(Fault::Protocol)));
}

#[test]
fn completion_slots_and_replies_are_isolated_per_endpoint() {
    let mut a = Pair::reliable();
    let mut b = Pair::reliable();
    a.edit("let val");
    b.edit("let val");
    // Each endpoint holds only its own slot, with its own query sequence.
    a.client
        .request(Action::Complete { at: 7, query: 1 })
        .unwrap();
    a.send();
    b.client
        .request(Action::Complete { at: 7, query: 2 })
        .unwrap();
    b.send();
    assert_eq!(a.cell.take_completion(), Some((7, 1)));
    assert_eq!(b.cell.take_completion(), Some((7, 2)));

    // Answering A delivers only to A; B waits for its own answer.
    a.cell
        .respond_completion(
            1,
            CompletionReply {
                range: 4..7,
                candidates: vec![Candidate {
                    name: "value".into(),
                    function: false,
                    arity: 0,
                }],
                truncated: false,
            },
        )
        .unwrap();
    assert!(matches!(
        a.recv().as_slice(),
        [Event::Candidates { query: 1, .. }]
    ));
    assert!(b.recv().is_empty());
    b.cell
        .respond_completion(
            2,
            CompletionReply {
                range: 4..7,
                candidates: vec![],
                truncated: true,
            },
        )
        .unwrap();
    assert!(matches!(
        b.recv().as_slice(),
        [Event::Candidates {
            query: 2,
            truncated: true,
            ..
        }]
    ));
}

#[test]
fn a_repeated_completion_frame_resolves_to_the_last_query() {
    let mut p = Pair::reliable();
    p.edit("let val");
    p.client
        .request(Action::Complete { at: 7, query: 1 })
        .unwrap();
    let frame = p.client.next_write().unwrap().unwrap();
    assert!(p.cell.receive(&mut frame.as_slice()).unwrap().is_none());
    // A peer repeats the action with the next sequence number and action
    // revision. The endpoint resolves to the last query and the session
    // stays healthy.
    let mut repeat = frame.clone();
    let sequence = frame_sequence(&repeat);
    let revision = u32::from_be_bytes(repeat[24..28].try_into().unwrap());
    repeat[16..24].copy_from_slice(&(sequence + 1).to_be_bytes());
    repeat[24..28].copy_from_slice(&(revision + 1).to_be_bytes());
    repeat[36..40].copy_from_slice(&2u32.to_be_bytes());
    assert!(p.cell.receive(&mut repeat.as_slice()).unwrap().is_none());
    assert_eq!(p.cell.take_completion(), Some((7, 2)));
    assert!(!p.cell.is_closed());
}

#[test]
fn a_disconnected_client_cannot_be_handed_a_stray_completion_reply() {
    let mut p = Pair::reliable();
    p.edit("let val");
    p.client
        .request(Action::Complete { at: 7, query: 1 })
        .unwrap();
    p.send();
    assert_eq!(p.cell.take_completion(), Some((7, 1)));
    // The client abandons the session while the query is pending. The
    // client-side slot clears, so a late answer can never resurrect or
    // corrupt it.
    p.client.disconnect();
    assert!(!p.client.editing());
    p.cell
        .respond_completion(
            1,
            CompletionReply {
                range: 4..7,
                candidates: vec![Candidate {
                    name: "value".into(),
                    function: false,
                    arity: 0,
                }],
                truncated: false,
            },
        )
        .unwrap();
    let mut bytes = Vec::new();
    while let Some(frame) = p.cell.next_write().unwrap() {
        bytes.extend(frame);
    }
    let mut input = bytes.as_slice();
    assert!(!input.is_empty());
    assert!(matches!(
        p.client.receive(&mut input),
        Err(Fault::Disconnected)
    ));

    // The Cell side is terminal too: no work is accepted after a disconnect
    // and the taken query is inert endpoint data.
    p.cell.disconnect();
    assert!(p.cell.is_closed());
    assert_eq!(p.cell.eof(), Err(Fault::Disconnected));
}

#[test]
fn an_interrupt_during_a_pending_completion_survives_either_ordering() {
    let mut p = Pair::reliable();
    p.edit("let val");
    // Ordering A: the answer is in flight when the interrupt lands. The
    // client holds the stale Candidates and the Discarded settles the
    // interrupt; the session never faults.
    p.client
        .request(Action::Complete { at: 7, query: 1 })
        .unwrap();
    p.send();
    p.cell.take_completion().expect("pending completion");
    p.cell
        .respond_completion(
            1,
            CompletionReply {
                range: 4..7,
                candidates: vec![Candidate {
                    name: "value".into(),
                    function: false,
                    arity: 0,
                }],
                truncated: false,
            },
        )
        .unwrap();
    assert!(matches!(
        p.client.interrupt(Instant::now()),
        Control::Deadline(_)
    ));
    assert!(p.send().is_none());
    // The held Candidates is dropped; Discarded settles the interrupt.
    assert_eq!(p.recv(), [Event::Discarded]);
    assert!(p.client.editing());
    // A fresh query works after the interrupt.
    p.client
        .request(Action::Complete { at: 7, query: 2 })
        .unwrap();
    p.send();
    let (at, query) = p.cell.take_completion().expect("fresh completion");
    assert_eq!((at, query), (7, 2));

    // Ordering B: the interrupt lands before the answer. The endpoint
    // abandons the query, so no stray Candidates can ever arrive.
    let mut q = Pair::reliable();
    q.edit("let val");
    q.client
        .request(Action::Complete { at: 7, query: 1 })
        .unwrap();
    q.send();
    assert!(matches!(
        q.client.interrupt(Instant::now()),
        Control::Deadline(_)
    ));
    assert!(q.send().is_none());
    assert_eq!(q.cell.take_completion(), None);
    assert_eq!(q.recv(), [Event::Discarded]);
    assert!(q.client.editing());
}

#[test]
fn a_raw_completion_frame_fills_the_slot() {
    let mut p = Pair::reliable();
    let sequence = edit_and_sequence(&mut p) + 1;
    let frame = raw_frame(25, sequence, 2, &complete_payload(7, 1));
    assert!(p.cell.receive(&mut frame.as_slice()).unwrap().is_none());
    assert_eq!(p.cell.take_completion(), Some((7, 1)));
}

#[test]
#[allow(
    clippy::reversed_empty_ranges,
    reason = "negative test: an inverted reply range must be rejected before encoding"
)]
fn completion_bounds_reject_oversize_and_malformed_answers() {
    // The client rejects an out-of-range cursor.
    let mut p = Pair::reliable();
    p.edit("let val");
    assert!(matches!(
        p.client.request(Action::Complete {
            at: SOURCE_BYTES + 1,
            query: 1
        }),
        Err(Fault::Protocol)
    ));

    // The endpoint rejects an out-of-range cursor in a well-formed frame.
    let mut p = Pair::reliable();
    let sequence = edit_and_sequence(&mut p) + 1;
    let frame = raw_frame(
        25,
        sequence,
        2,
        &complete_payload(SOURCE_BYTES as u32 + 1, 1),
    );
    assert!(matches!(
        p.cell.receive(&mut frame.as_slice()),
        Err(Fault::Oversize)
    ));

    // The endpoint rejects an oversize candidate count and invalid reply
    // ranges before encoding.
    let mut p = Pair::reliable();
    p.edit("let val");
    assert!(matches!(
        p.cell.respond_completion(
            1,
            CompletionReply {
                range: 4..7,
                candidates: vec![
                    Candidate {
                        name: "a".into(),
                        function: false,
                        arity: 0,
                    };
                    u16::MAX as usize + 1
                ],
                truncated: false,
            },
        ),
        Err(Fault::Oversize)
    ));
    assert!(matches!(
        p.cell.respond_completion(
            1,
            CompletionReply {
                range: 7..4,
                candidates: vec![],
                truncated: false,
            },
        ),
        Err(Fault::Protocol)
    ));
    assert!(matches!(
        p.cell.respond_completion(
            1,
            CompletionReply {
                range: 0..(SOURCE_BYTES + 1),
                candidates: vec![],
                truncated: false,
            },
        ),
        Err(Fault::Oversize)
    ));

    // A malformed candidate list at the client fails closed: the header
    // claims two candidates the payload does not carry. The client has seen
    // Ready(1) and Draft(2); the stray frame is 3.
    let mut p = Pair::reliable();
    p.edit("let val");
    p.client
        .request(Action::Complete { at: 7, query: 1 })
        .unwrap();
    p.send();
    let frame = raw_frame(26, 3, 1, &candidates_payload(1, 4, 7, 2));
    let mut input = frame.as_slice();
    assert!(matches!(p.client.receive(&mut input), Err(Fault::Protocol)));
}

#[test]
fn completion_shell_drain_answers_a_query() {
    let id = NonZeroU64::new(1).unwrap();
    let mut client = Client::new(id, PasteFraming::Reliable);
    let mut shell = Shell::new(id);
    // Hello handshake: the client's first write is Hello; the Cell answers
    // with Ready.
    let hello = client.next_write().unwrap().expect("hello frame");
    let mut input = hello.as_slice();
    assert!(shell.receive(&mut input).unwrap().is_none());
    let ready = shell.next_write().unwrap().expect("ready frame");
    let mut input = ready.as_slice();
    assert!(matches!(
        client.receive(&mut input).unwrap(),
        Some(Event::Ready)
    ));
    // A draft edit.
    client
        .request(Action::Edit {
            range: 0..0,
            text: "let val",
        })
        .unwrap();
    let frame = client.next_write().unwrap().unwrap();
    let mut input = frame.as_slice();
    assert!(shell.receive(&mut input).unwrap().is_none());
    let draft = shell.next_write().unwrap().unwrap();
    let mut input = draft.as_slice();
    assert!(matches!(
        client.receive(&mut input).unwrap(),
        Some(Event::Draft(Change::Applied))
    ));
    // The Shell drain answers the query from the session's own (empty)
    // directory: a definitive empty answer, not a fault.
    client
        .request(Action::Complete { at: 7, query: 1 })
        .unwrap();
    let frame = client.next_write().unwrap().unwrap();
    let mut input = frame.as_slice();
    assert!(shell.receive(&mut input).unwrap().is_none());
    let candidates = shell.next_write().unwrap().expect("Candidates reply");
    let mut input = candidates.as_slice();
    let Some(Event::Candidates {
        query, candidates, ..
    }) = client.receive(&mut input).unwrap()
    else {
        panic!("expected a Candidates event");
    };
    assert_eq!(query, 1);
    assert!(candidates.is_empty());
    assert!(client.editing());
}

#[test]
fn completion_shell_drain_preserves_a_qualified_range_mid_draft() {
    let id = NonZeroU64::new(1).unwrap();
    let mut client = Client::new(id, PasteFraming::Reliable);
    let mut shell = Shell::new(id);
    let hello = client.next_write().unwrap().expect("hello frame");
    let mut input = hello.as_slice();
    assert!(shell.receive(&mut input).unwrap().is_none());
    let ready = shell.next_write().unwrap().expect("ready frame");
    let mut input = ready.as_slice();
    assert!(matches!(
        client.receive(&mut input).unwrap(),
        Some(Event::Ready)
    ));
    let draft = "let x = List::fo + 1";
    let cursor = draft.find("List::fo").unwrap() + "List::fo".len();
    client
        .request(Action::Edit {
            range: 0..0,
            text: draft,
        })
        .unwrap();
    let frame = client.next_write().unwrap().unwrap();
    let mut input = frame.as_slice();
    assert!(shell.receive(&mut input).unwrap().is_none());
    let applied = shell.next_write().unwrap().unwrap();
    let mut input = applied.as_slice();
    assert!(matches!(
        client.receive(&mut input).unwrap(),
        Some(Event::Draft(Change::Applied))
    ));

    client
        .request(Action::Complete {
            at: cursor,
            query: 1,
        })
        .unwrap();
    let frame = client.next_write().unwrap().unwrap();
    let mut input = frame.as_slice();
    assert!(shell.receive(&mut input).unwrap().is_none());
    assert_eq!(shell.draft(), Some(draft));
    let candidate = shell.next_write().unwrap().expect("Candidates reply");
    let mut input = candidate.as_slice();
    let Some(Event::Candidates {
        query,
        range,
        candidates,
        truncated,
    }) = client.receive(&mut input).unwrap()
    else {
        panic!("expected a Candidates event");
    };
    assert_eq!(query, 1);
    assert_eq!(range, 14..16);
    assert!(candidates.is_empty());
    assert!(!truncated);
    assert!(client.editing());
    // The qualified query never submits, evaluates or alters the draft.
    assert_eq!(shell.draft(), Some(draft));
}

#[test]
fn a_stray_completion_reply_after_settlement_fails_closed() {
    let mut p = Pair::reliable();
    p.edit("let val");
    p.client
        .request(Action::Complete { at: 7, query: 1 })
        .unwrap();
    p.send();
    p.cell.take_completion().expect("pending completion");
    p.cell
        .respond_completion(
            1,
            CompletionReply {
                range: 4..7,
                candidates: vec![],
                truncated: false,
            },
        )
        .unwrap();
    assert!(matches!(
        p.recv().as_slice(),
        [Event::Candidates { query: 1, .. }]
    ));
    // With no pending query, a well-formed but stray Candidates frame
    // fails closed. The Cell has emitted Ready(1), Draft(2),
    // Candidates(3); the stray frame is 4.
    let frame = raw_frame(26, 4, 1, &candidates_payload(1, 4, 7, 0));
    let mut input = frame.as_slice();
    assert!(matches!(p.client.receive(&mut input), Err(Fault::Protocol)));
}

#[test]
fn a_revision_zero_completion_interrupt_is_not_a_protocol_fault() {
    let mut p = Pair::reliable();
    // No draft edits: the completion query is the session's first action.
    p.client
        .request(Action::Complete { at: 0, query: 1 })
        .unwrap();
    assert!(p.send().is_none());
    assert_eq!(p.cell.take_completion(), Some((0, 1)));
    assert!(matches!(
        p.client.interrupt(Instant::now()),
        Control::Deadline(_)
    ));
    assert!(p.send().is_none());
    assert_eq!(p.recv(), [Event::Discarded]);
    assert!(p.client.editing());
}

#[test]
fn interrupting_an_unsent_completion_query_settles() {
    let mut p = Pair::reliable();
    p.edit("let val");
    p.client
        .request(Action::Complete { at: 7, query: 1 })
        .unwrap();
    // The query frame was never sent; the interrupt replaces it.
    assert!(matches!(
        p.client.interrupt(Instant::now()),
        Control::Deadline(_)
    ));
    assert!(p.send().is_none());
    assert_eq!(p.cell.take_completion(), None);
    assert_eq!(p.recv(), [Event::Discarded]);
    assert!(p.client.editing());
}

#[test]
fn a_version_mismatch_is_reported_incompatible() {
    let mut p = Pair::reliable();
    // A peer speaking protocol version 1 is incompatible; no cross-version
    // compatibility is attempted.
    let mut header = [0u8; 32];
    header[..3].copy_from_slice(b"GS\x01");
    let mut input = header.as_slice();
    assert_eq!(p.client.receive(&mut input), Err(Fault::Incompatible(1)));
    let mut q = Pair::reliable();
    let mut foreign = [0u8; 32];
    foreign[..3].copy_from_slice(b"XX\x02");
    let mut input = foreign.as_slice();
    assert_eq!(q.client.receive(&mut input), Err(Fault::Protocol));
}
