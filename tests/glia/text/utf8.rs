// Standalone #1137 reference fixture. Compile with rustc --test.
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadFailure {
    Reset,
    Denied,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Fault {
    Malformed(usize),
    Truncated(Range<usize>),
    Upstream { at: usize, cause: ReadFailure },
}

#[derive(Debug, PartialEq, Eq)]
struct Scalar(char, Range<usize>);

type Observation = Result<Option<Scalar>, Fault>;
type Chunk<'a> = Result<&'a [u8], ReadFailure>;

struct Decoder<'a, I> {
    source: I,
    unread: &'a [u8],
    at: usize,
    terminal: Option<Result<(), Fault>>,
    pulls: usize,
    peak_carry: usize,
}

impl<'a, I: Iterator<Item = Chunk<'a>>> Decoder<'a, I> {
    fn new(source: I) -> Self {
        Self {
            source,
            unread: &[],
            at: 0,
            terminal: None,
            pulls: 0,
            peak_carry: 0,
        }
    }

    fn byte(&mut self) -> Result<Option<u8>, Fault> {
        loop {
            if let Some((&byte, rest)) = self.unread.split_first() {
                self.unread = rest;
                self.at += 1;
                return Ok(Some(byte));
            }
            self.pulls += 1;
            match self.source.next() {
                Some(Ok(chunk)) => self.unread = chunk,
                Some(Err(cause)) => return Err(Fault::Upstream { at: self.at, cause }),
                None => return Ok(None),
            }
        }
    }

    fn scalar(&mut self) -> Observation {
        if let Some(terminal) = &self.terminal {
            return terminal.clone().map(|()| None);
        }
        let result = self.decode_one();
        match &result {
            Ok(Some(_)) => {}
            Ok(None) => self.terminal = Some(Ok(())),
            Err(fault) => self.terminal = Some(Err(fault.clone())),
        }
        result
    }

    fn decode_one(&mut self) -> Observation {
        let start = self.at;
        let Some(lead) = self.byte()? else {
            return Ok(None);
        };
        let (width, value, second) = match lead {
            0x00..=0x7f => (1, lead, 0x80..=0xbf),
            0xc2..=0xdf => (2, lead & 0x1f, 0x80..=0xbf),
            0xe0 => (3, lead & 0x0f, 0xa0..=0xbf),
            0xed => (3, lead & 0x0f, 0x80..=0x9f),
            0xe1..=0xef => (3, lead & 0x0f, 0x80..=0xbf),
            0xf0 => (4, lead & 0x07, 0x90..=0xbf),
            0xf4 => (4, lead & 0x07, 0x80..=0x8f),
            0xf1..=0xf3 => (4, lead & 0x07, 0x80..=0xbf),
            _ => return Err(Fault::Malformed(start)),
        };
        let mut scalar = u32::from(value);
        for index in 1..width {
            // The accumulator holds the prefix. No chunk copy or byte queue.
            self.peak_carry = self.peak_carry.max(index);
            let Some(byte) = self.byte()? else {
                return Err(Fault::Truncated(start..self.at));
            };
            let allowed = if index == 1 {
                second.clone()
            } else {
                0x80..=0xbf
            };
            if !allowed.contains(&byte) {
                return Err(Fault::Malformed(start));
            }
            let value = byte & 0x3f;
            scalar = (scalar << 6) | u32::from(value);
        }
        Ok(Some(Scalar(
            char::from_u32(scalar).unwrap(),
            start..self.at,
        )))
    }
}

// One independent whole-input oracle. UTF-8 validation uses the standard
// library and does not share the incremental decoder's byte classification.
fn oracle(bytes: &[u8], cause: Option<ReadFailure>) -> Vec<Observation> {
    let (end, malformed) = match std::str::from_utf8(bytes) {
        Ok(_) => (bytes.len(), false),
        Err(error) => (error.valid_up_to(), error.error_len().is_some()),
    };
    let valid = std::str::from_utf8(&bytes[..end]).unwrap();
    let mut trace: Vec<_> = valid
        .char_indices()
        .map(|(at, char)| Ok(Some(Scalar(char, at..at + char.len_utf8()))))
        .collect();
    trace.push(if malformed {
        Err(Fault::Malformed(end))
    } else if let Some(cause) = cause {
        Err(Fault::Upstream {
            at: bytes.len(),
            cause,
        })
    } else if end < bytes.len() {
        Err(Fault::Truncated(end..bytes.len()))
    } else {
        Ok(None)
    });
    trace
}

fn partitions(bytes: &[u8]) -> impl Iterator<Item = Vec<Chunk<'_>>> {
    (0..1 << bytes.len().saturating_sub(1)).map(|mask| {
        let mut chunks = vec![Ok(&[][..])];
        let mut start = 0;
        for at in 1..bytes.len() {
            if mask & (1 << (at - 1)) != 0 {
                chunks.push(Ok(&bytes[start..at]));
                chunks.push(Ok(&[]));
                start = at;
            }
        }
        chunks.push(Ok(&bytes[start..]));
        chunks.push(Ok(&[]));
        chunks
    })
}

fn observe(chunks: Vec<Chunk<'_>>) -> Vec<Observation> {
    let mut decoder = Decoder::new(chunks.into_iter());
    assert_eq!(decoder.pulls, 0);
    let mut trace = Vec::new();
    loop {
        let observation = decoder.scalar();
        let pulls = decoder.pulls;
        let at = decoder.at;
        if !matches!(observation, Ok(Some(_))) {
            for _ in 0..2 {
                assert_eq!(decoder.scalar(), observation);
                assert_eq!((decoder.pulls, decoder.at), (pulls, at));
            }
            trace.push(observation);
            assert!(decoder.peak_carry <= 3);
            return trace;
        }
        trace.push(observation);
    }
}

#[test]
fn every_partition_preserves_output_positions_and_terminal_cause() {
    let cases: &[&[u8]] = &[
        b"",
        b"\0",
        "é€🦀".as_bytes(),
        "é\0🦀".as_bytes(),
        "\u{7f}\u{80}\u{7ff}\u{800}".as_bytes(),
        "\u{d7ff}\u{e000}\u{ffff}".as_bytes(),
        "\u{10000}\u{10ffff}".as_bytes(),
        b"\xc3\xa9\0\x80tail",
        b"\xc3\xa9\xc0\xaf",
        b"x\xe0\x9f\xbf",
        b"x\xf0\x8f\xbf\xbf",
        b"x\xed\xa0\x80",
        b"x\xf4\x90\x80\x80",
        b"x\xf5\x80\x80\x80",
        b"x\xff",
        b"x\xe2!\xac",
        b"x\xe2\x82!",
        b"x\xf0\x90\x80!",
    ];
    let mut runs = 0;
    for bytes in cases {
        // Every prefix includes clean EOF and transport failure in each carry state.
        for end in 0..=bytes.len() {
            let prefix = &bytes[..end];
            for cause in [None, Some(ReadFailure::Reset), Some(ReadFailure::Denied)] {
                let expected = oracle(prefix, cause);
                for mut chunks in partitions(prefix) {
                    if let Some(cause) = cause {
                        chunks.push(Err(cause));
                        chunks.push(Ok(b"unreachable"));
                    }
                    assert_eq!(observe(chunks), expected, "{prefix:02x?} {cause:?}");
                    runs += 1;
                }
            }
        }
    }
    println!("{runs} partition and terminal combinations");
}

#[test]
fn all_leads_and_continuation_byte_values() {
    for lead in 0..=255 {
        for next in 0..=255 {
            let bytes = [lead, next, 0x80, 0x80];
            assert_eq!(
                observe(vec![Ok(&bytes[..1]), Ok(&bytes[1..])]),
                oracle(&bytes, None)
            );
        }
    }
}

#[test]
fn carry_and_refills_stay_bounded() {
    // Reuse a single four-byte backing for a long synthetic stream. Split
    // every scalar into single bytes. Count output without collecting it.
    let bytes = "🦀".as_bytes();
    let count = 262_144;
    let source = bytes.chunks(1).map(Ok).cycle().take(count * bytes.len());
    let mut decoder = Decoder::new(source);
    for index in 0..count {
        let at = index * bytes.len();
        assert_eq!(decoder.scalar(), Ok(Some(Scalar('🦀', at..at + 4))));
        assert_eq!(decoder.pulls, at + 4);
        assert!(decoder.unread.is_empty());
    }
    assert_eq!(decoder.scalar(), Ok(None));
    assert_eq!(decoder.peak_carry, 3);
    assert_eq!(decoder.pulls, 1_048_577);
}

#[test]
fn negative_controls_distinguish_incorrect_observations() {
    // A strict validator applied per chunk rejects a valid split scalar.
    let bytes = "xé".as_bytes();
    let chunk_local = oracle(&bytes[..2], None);
    assert_eq!(chunk_local.last(), Some(&Err(Fault::Truncated(1..2))));
    assert_ne!(chunk_local, oracle(bytes, None));

    // Returning only a failed chunk result loses the confirmed prefix.
    let expected = vec![Ok(Some(Scalar('é', 0..2))), Err(Fault::Malformed(2))];
    assert_eq!(observe(vec![Ok(b"\xc3\xa9\xff")]), expected);
    let mut atomic_chunk = oracle(b"\xc3\xa9\xff", None);
    atomic_chunk.retain(Result::is_err);
    assert_eq!(atomic_chunk, vec![Err(Fault::Malformed(2))]);
    assert_ne!(atomic_chunk, expected);

    // Replacing a read failure with EOF gives the wrong terminal cause.
    let bytes = b"x\xe2\x82";
    let failed = observe(vec![Ok(bytes), Err(ReadFailure::Reset)]);
    assert_eq!(
        failed.last(),
        Some(&Err(Fault::Upstream {
            at: 3,
            cause: ReadFailure::Reset
        }))
    );
    assert_ne!(failed, oracle(bytes, None));
}

#[path = "records.rs"]
mod records;
