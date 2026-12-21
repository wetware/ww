use super::*;

// Candidate policies. These fixture choices do not define Glia behavior.
#[derive(Clone, Copy)]
enum Delimiters {
    Lf,
    LfOrCrlf,
}

#[derive(Clone, Copy)]
enum FinalRecord {
    Emit,
    Drop,
}

#[derive(Debug, PartialEq, Eq)]
enum Ending {
    Lf,
    Crlf,
    Eof,
}

#[derive(Debug, PartialEq, Eq)]
struct Record {
    text: String,
    source: Range<usize>,
    ending: Ending,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RecordFault {
    Text(Fault),
    Oversize { record: usize, scalar: usize },
}

#[derive(Debug, PartialEq, Eq)]
enum Step {
    Pending,
    Record(Record),
    End,
}

struct Records<const N: usize> {
    delimiters: Delimiters,
    final_record: FinalRecord,
    payload: [u8; N],
    len: usize,
    start: usize,
    cr: Option<usize>,
    fault: Option<RecordFault>,
}

impl<const N: usize> Records<N> {
    fn new(delimiters: Delimiters, final_record: FinalRecord) -> Self {
        Self {
            delimiters,
            final_record,
            payload: [0; N],
            len: 0,
            start: 0,
            cr: None,
            fault: None,
        }
    }

    fn append(&mut self, char: char, at: usize) -> Result<(), RecordFault> {
        let end = self.len + char.len_utf8();
        let Some(space) = self.payload.get_mut(self.len..end) else {
            return Err(RecordFault::Oversize {
                record: self.start,
                scalar: at,
            });
        };
        char.encode_utf8(space);
        self.len = end;
        Ok(())
    }

    fn emit(&mut self, end: usize, ending: Ending) -> Step {
        let text = std::str::from_utf8(&self.payload[..self.len])
            .unwrap()
            .to_owned();
        let source = self.start..end;
        self.start = end;
        self.len = 0;
        Step::Record(Record {
            text,
            source,
            ending,
        })
    }

    fn step<'a>(
        &mut self,
        decoder: &mut Decoder<'a, impl Iterator<Item = Chunk<'a>>>,
    ) -> Result<Step, RecordFault> {
        if let Some(fault) = &self.fault {
            return Err(fault.clone());
        }
        let result = self.accept(decoder.scalar(), decoder.at);
        if let Err(fault) = &result {
            self.fault = Some(fault.clone());
        }
        result
    }

    fn accept(&mut self, scalar: Observation, at: usize) -> Result<Step, RecordFault> {
        let scalar = scalar.map_err(RecordFault::Text)?;
        let cr = self.cr.take();
        if matches!(scalar, Some(Scalar('\n', _))) {
            let ending = if cr.is_some() {
                Ending::Crlf
            } else {
                Ending::Lf
            };
            return Ok(self.emit(at, ending));
        }
        if let Some(at) = cr {
            self.append('\r', at)?;
        }
        match scalar {
            Some(Scalar('\r', range)) if matches!(self.delimiters, Delimiters::LfOrCrlf) => {
                self.cr = Some(range.start);
            }
            Some(Scalar(char, range)) => self.append(char, range.start)?,
            None if self.len > 0 && matches!(self.final_record, FinalRecord::Emit) => {
                return Ok(self.emit(at, Ending::Eof));
            }
            None => return Ok(Step::End),
        }
        Ok(Step::Pending)
    }

    fn next<'a>(
        &mut self,
        decoder: &mut Decoder<'a, impl Iterator<Item = Chunk<'a>>>,
    ) -> Result<Step, RecordFault> {
        loop {
            let step = self.step(decoder)?;
            if step != Step::Pending {
                return Ok(step);
            }
        }
    }
}

fn record(text: &str, source: Range<usize>, ending: Ending) -> Result<Step, RecordFault> {
    Ok(Step::Record(Record {
        text: text.into(),
        source,
        ending,
    }))
}

fn check<const N: usize>(
    bytes: &[u8],
    delimiters: Delimiters,
    final_record: FinalRecord,
    cause: Option<ReadFailure>,
    expected: &[Result<Step, RecordFault>],
) {
    for mut chunks in partitions(bytes) {
        if let Some(cause) = cause {
            chunks.push(Err(cause));
        }
        let mut decoder = Decoder::new(chunks.into_iter());
        let mut records = Records::<N>::new(delimiters, final_record);
        for observation in expected {
            assert_eq!(&records.next(&mut decoder), observation, "{bytes:02x?}");
        }
        let pulls = decoder.pulls;
        assert_eq!(&records.next(&mut decoder), expected.last().unwrap());
        assert_eq!(decoder.pulls, pulls);
    }
}

#[test]
fn candidate_record_boundaries_and_original_spans() {
    use Delimiters::*;
    use FinalRecord::*;
    let bytes = "é\r\n\nx\r".as_bytes();
    check::<4>(
        bytes,
        LfOrCrlf,
        Emit,
        None,
        &[
            record("é", 0..4, Ending::Crlf),
            record("", 4..5, Ending::Lf),
            record("x\r", 5..7, Ending::Eof),
            Ok(Step::End),
        ],
    );
    check::<4>(
        bytes,
        Lf,
        Drop,
        None,
        &[
            record("é\r", 0..4, Ending::Lf),
            record("", 4..5, Ending::Lf),
            Ok(Step::End),
        ],
    );
    check::<0>(b"", LfOrCrlf, Emit, None, &[Ok(Step::End)]);
    check::<0>(
        b"\r\n\n",
        LfOrCrlf,
        Emit,
        None,
        &[
            record("", 0..2, Ending::Crlf),
            record("", 2..3, Ending::Lf),
            Ok(Step::End),
        ],
    );
}

#[test]
fn bounds_and_failures_preserve_complete_records() {
    use Delimiters::LfOrCrlf;
    use FinalRecord::Emit;
    let full = "é\r\n".as_bytes();
    check::<2>(
        full,
        LfOrCrlf,
        Emit,
        None,
        &[record("é", 0..4, Ending::Crlf), Ok(Step::End)],
    );
    check::<2>(
        "a\néé\n".as_bytes(),
        LfOrCrlf,
        Emit,
        None,
        &[
            record("a", 0..2, Ending::Lf),
            Err(RecordFault::Oversize {
                record: 2,
                scalar: 4,
            }),
        ],
    );
    check::<1>(
        b"x\r",
        LfOrCrlf,
        Emit,
        None,
        &[Err(RecordFault::Oversize {
            record: 0,
            scalar: 1,
        })],
    );
    check::<2>(
        b"a\nx\xff",
        LfOrCrlf,
        Emit,
        None,
        &[
            record("a", 0..2, Ending::Lf),
            Err(RecordFault::Text(Fault::Malformed(3))),
        ],
    );
    check::<2>(
        b"a\nx\xe2",
        LfOrCrlf,
        Emit,
        None,
        &[
            record("a", 0..2, Ending::Lf),
            Err(RecordFault::Text(Fault::Truncated(3..4))),
        ],
    );
    check::<2>(
        b"a\nx\r",
        LfOrCrlf,
        Emit,
        Some(ReadFailure::Reset),
        &[
            record("a", 0..2, Ending::Lf),
            Err(RecordFault::Text(Fault::Upstream {
                at: 4,
                cause: ReadFailure::Reset,
            })),
        ],
    );
}

#[test]
fn stopping_and_cooperative_pause_keep_shared_suffix() {
    let chunks: [Chunk<'_>; 3] = [Ok(b"first\nnext\r"), Ok(b"\nend"), Err(ReadFailure::Reset)];
    let mut decoder = Decoder::new(chunks.into_iter());
    let mut records = Records::<5>::new(Delimiters::LfOrCrlf, FinalRecord::Emit);
    assert_eq!(decoder.pulls, 0);
    // Stop after one record. The current chunk also contains the next payload.
    assert_eq!(
        records.next(&mut decoder),
        record("first", 0..6, Ending::Lf)
    );
    assert_eq!((decoder.pulls, decoder.unread), (1, &b"next\r"[..]));
    for _ in 0..5 {
        assert_eq!(records.step(&mut decoder), Ok(Step::Pending));
    }
    // A cooperative pause between scalar steps leaves the possible CRLF
    // delimiter and payload in the same state used by the next demand.
    assert_eq!((decoder.pulls, decoder.at, records.cr), (1, 11, Some(10)));
    assert_eq!(&records.payload[..records.len], b"next");
    assert_eq!(
        records.next(&mut decoder),
        record("next", 6..12, Ending::Crlf)
    );
    assert_eq!((decoder.pulls, decoder.unread), (2, &b"end"[..]));
    assert_eq!(
        records.next(&mut decoder),
        Err(RecordFault::Text(Fault::Upstream {
            at: 15,
            cause: ReadFailure::Reset,
        }))
    );

    // A cursor that discards buffered bytes on early stop loses "next".
    let mut decoder = Decoder::new(chunks.into_iter());
    let mut records = Records::<5>::new(Delimiters::LfOrCrlf, FinalRecord::Emit);
    assert_eq!(
        records.next(&mut decoder),
        record("first", 0..6, Ending::Lf)
    );
    decoder.unread = &[];
    assert_eq!(records.next(&mut decoder), record("", 6..7, Ending::Lf));
}

#[test]
fn oversize_stops_without_reading_to_delimiter() {
    // An unbounded delimiter-free source exposes a drain-on-error policy.
    let mut decoder = Decoder::new(std::iter::repeat(Ok(&b"x"[..])).take(1_048_576));
    let mut records = Records::<16>::new(Delimiters::LfOrCrlf, FinalRecord::Emit);
    let oversize = Err(RecordFault::Oversize {
        record: 0,
        scalar: 16,
    });
    assert_eq!(records.next(&mut decoder), oversize);
    assert_eq!(records.next(&mut decoder), oversize);
    assert_eq!((decoder.pulls, decoder.at, records.len), (17, 17, 16));
}

#[test]
fn word_boundary_candidates_disagree_on_nonbreaking_space() {
    let text = "one\u{a0}two\tthree";
    assert_eq!(
        text.split_ascii_whitespace().collect::<Vec<_>>(),
        ["one\u{a0}two", "three"]
    );
    assert_eq!(
        text.split_whitespace().collect::<Vec<_>>(),
        ["one", "two", "three"]
    );
}
