//! Decode physical input only. The Cell decides whether Enter can submit.
use super::tty::Terminal;
use anyhow::{bail, ensure, Result};
use glia_shell::{transport::SOURCE_BYTES, PasteFraming};
use std::collections::VecDeque;
use std::time::Duration;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Key {
    Insert(String),
    Paste(String),
    Enter,
    Newline,
    Submit,
    Eof,
    Backspace,
    Delete,
    Left,
    Right,
    Home,
    End,
    Clear,
    Older,
    Newer,
    Search,
    Escape,
    Tab,
    BackTab,
}

#[derive(Default)]
pub(super) struct Keys {
    queue: VecDeque<Key>,
    bytes: usize,
    escape: Vec<u8>,
    escape_emitted: bool,
    paste: Option<Vec<u8>>,
    partial: Vec<u8>,
    reliable: bool,
}

impl Keys {
    /// Require confirmation of enabled bracketed paste. Do not infer it from
    /// TERM. Preserve typed input even when it races the terminal response.
    pub(super) async fn negotiate(&mut self, tty: &Terminal<'_>) -> Result<PasteFraming> {
        tty.write(b"\x1b[?2004$p").await?;
        let mut buf = [0; 1024];
        let probe = async {
            while !self.reliable {
                let n = tty.read(&mut buf).await?;
                ensure!(n != 0, "terminal closed during setup");
                ensure!(self.feed(&buf[..n])? == 0, "shell setup interrupted");
            }
            Ok::<_, anyhow::Error>(())
        };
        match tokio::time::timeout(Duration::from_millis(400), probe).await {
            Ok(result) => {
                result?;
                Ok(PasteFraming::Reliable)
            }
            Err(_) => Ok(PasteFraming::Unreliable),
        }
    }

    fn emit(&mut self, key: Key) -> Result<()> {
        ensure!(self.queue.len() < 4096, "too many pending terminal actions");
        self.bytes += match &key {
            Key::Insert(s) | Key::Paste(s) => s.len(),
            _ => 0,
        };
        ensure!(self.bytes <= SOURCE_BYTES, "terminal input queue full");
        self.queue.push_back(key);
        Ok(())
    }

    pub(super) fn pop(&mut self) -> Option<Key> {
        let key = self.queue.pop_front()?;
        if let Key::Insert(s) | Key::Paste(s) = &key {
            self.bytes -= s.len();
        }
        Some(key)
    }

    pub(super) fn lone_escape(&self) -> bool {
        self.escape.as_slice() == [27]
    }

    fn delayed_escape_prefix(bytes: &[u8]) -> bool {
        // Only the bracketed-paste opener is expected to arrive delayed after
        // its leading ESC. Other following bytes are literal user input.
        b"\x1b[200~".starts_with(bytes)
    }

    pub(super) fn flush_escape(&mut self) -> Result<()> {
        if self.lone_escape() && !self.escape_emitted {
            self.emit(Key::Escape)?;
            // Keep the pending ESC so a delayed CSI or paste opener still decodes.
            self.escape_emitted = true;
        }
        Ok(())
    }

    // One read may span part of a UTF-8 scalar, an escape or a paste. Only
    // complete edits enter the queue. Interrupt bypasses a stalled writer.
    pub(super) fn feed(&mut self, bytes: &[u8]) -> Result<usize> {
        let mut interrupts = 0;
        let mut replay = VecDeque::new();
        let mut position = 0;
        loop {
            let b = if let Some(byte) = replay.pop_front() {
                byte
            } else if let Some(&byte) = bytes.get(position) {
                position += 1;
                byte
            } else {
                break;
            };
            if let Some(paste) = &mut self.paste {
                const END: &[u8] = b"\x1b[201~";
                ensure!(
                    paste.len() < SOURCE_BYTES + END.len(),
                    "paste exceeds draft limit"
                );
                paste.push(b);
                if paste.ends_with(END) {
                    paste.truncate(paste.len() - END.len());
                    let s = String::from_utf8(self.paste.take().unwrap())?;
                    self.emit(Key::Paste(s))?;
                }
                continue;
            }
            if b == 3 {
                interrupts += 1;
                self.queue.clear();
                self.bytes = 0;
                self.partial.clear();
                self.escape.clear();
                self.escape_emitted = false;
                continue;
            }
            if !self.escape.is_empty() {
                // A lone Escape must never consume the next paste opener.
                if b == 27 {
                    // A new Escape starts a fresh pending prefix, even if an
                    // earlier lone Escape was already emitted after timeout.
                    self.escape_emitted = false;
                    self.escape.truncate(1);
                    continue;
                }
                if self.escape.as_slice() == [27] && b != b'[' && b != b'O' {
                    let emitted = self.escape_emitted;
                    self.escape.clear();
                    self.escape_emitted = false;
                    if !emitted {
                        self.emit(Key::Escape)?;
                    }
                    // Process the following byte normally instead of dropping it.
                } else {
                    if self.escape_emitted {
                        let mut candidate = self.escape.clone();
                        candidate.push(b);
                        if !Self::delayed_escape_prefix(&candidate) {
                            replay.extend(self.escape[1..].iter().copied());
                            replay.push_back(b);
                            self.escape.clear();
                            self.escape_emitted = false;
                            continue;
                        }
                    }
                    ensure!(self.escape.len() < 32, "invalid terminal escape");
                    self.escape.push(b);
                    if self.escape == b"\x1b[" || self.escape == b"\x1bO" {
                        continue;
                    }
                    if (0x40..=0x7e).contains(&b) || self.escape.len() == 2 {
                        let key = match self.escape.as_slice() {
                            b"\x1b[200~" => {
                                self.paste = Some(Vec::new());
                                None
                            }
                            b"\x1b[?2004;1$y" | b"\x1b[?2004;3$y" => {
                                self.reliable = true;
                                None
                            }
                            b"\x1b[A" | b"\x1bOA" => Some(Key::Older),
                            b"\x1b[B" | b"\x1bOB" => Some(Key::Newer),
                            b"\x1b[C" | b"\x1bOC" => Some(Key::Right),
                            b"\x1b[D" | b"\x1bOD" => Some(Key::Left),
                            b"\x1b[H" | b"\x1bOH" => Some(Key::Home),
                            b"\x1b[F" | b"\x1bOF" => Some(Key::End),
                            b"\x1b[Z" => Some(Key::BackTab),
                            b"\x1b[3~" => Some(Key::Delete),
                            _ => None,
                        };
                        self.escape.clear();
                        self.escape_emitted = false;
                        if let Some(key) = key {
                            self.emit(key)?;
                        }
                    }
                    continue;
                }
            }
            if b >= 32 && b != 127 {
                self.partial.push(b);
                match std::str::from_utf8(&self.partial) {
                    Ok(s) => {
                        if let Some(Key::Insert(last)) = self
                            .queue
                            .back_mut()
                            .filter(|k| matches!(k, Key::Insert(t) if t.len() < 4096))
                        {
                            ensure!(
                                self.bytes + s.len() <= SOURCE_BYTES,
                                "terminal input queue full"
                            );
                            self.bytes += s.len();
                            last.push_str(s);
                        } else {
                            self.emit(Key::Insert(s.to_owned()))?;
                        }
                        self.partial.clear();
                    }
                    Err(e) if e.error_len().is_none() => {}
                    Err(_) => bail!("invalid UTF-8 terminal input"),
                }
                continue;
            }
            ensure!(self.partial.is_empty(), "incomplete UTF-8 terminal input");
            let key = match b {
                27 => {
                    self.escape.push(b);
                    continue;
                }
                1 => Key::Home,
                5 => Key::End,
                4 => Key::Eof,
                7 => Key::Submit,
                10 => Key::Newline,
                // Framing confirmation cannot retroactively authorize a
                // line break that arrived before the response.
                13 if self.reliable => Key::Enter,
                13 => Key::Newline,
                8 | 127 => Key::Backspace,
                18 => Key::Search,
                21 => Key::Clear,
                9 => Key::Tab,
                26 | 28 => bail!("shell terminated"),
                _ => continue,
            };
            self.emit(key)?;
        }
        Ok(interrupts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paste_survives_every_split_and_interrupt_never_submits() {
        let bytes = "\x1b[200~é\n\u{3}\r\x1b[201~".as_bytes();
        for split in 0..=bytes.len() {
            let mut k = Keys::default();
            assert_eq!(k.feed(&bytes[..split]).unwrap(), 0);
            assert_eq!(k.feed(&bytes[split..]).unwrap(), 0);
            assert_eq!(k.pop(), Some(Key::Paste("é\n\u{3}\r".into())));
            assert_eq!(k.pop(), None);
            assert_eq!(k.feed(b"x\r\x03").unwrap(), 1);
            assert!(k.pop().is_none());
        }
    }

    #[test]
    fn confirmation_never_submits_earlier_input_or_a_split_paste() {
        let input = b"21\r\x1b[?2004;1$y\x1b\x1b[200~42\r\x1b[201~\r";
        for split in 0..=input.len() {
            let mut k = Keys::default();
            k.feed(&input[..split]).unwrap();
            k.feed(&input[split..]).unwrap();
            assert_eq!(k.pop(), Some(Key::Insert("21".into())));
            assert_eq!(k.pop(), Some(Key::Newline));
            assert_eq!(k.pop(), Some(Key::Paste("42\r".into())));
            assert_eq!(k.pop(), Some(Key::Enter));
            assert_eq!(k.pop(), None);
        }
    }

    #[test]
    fn unframed_line_breaks_and_history_never_issue_explicit_submit() {
        let mut k = Keys::default();
        k.feed(b"x\r\n\x1b[A\x07").unwrap();
        assert_eq!(k.pop(), Some(Key::Insert("x".into())));
        assert_eq!(k.pop(), Some(Key::Newline));
        assert_eq!(k.pop(), Some(Key::Newline));
        assert_eq!(k.pop(), Some(Key::Older));
        assert_eq!(k.pop(), Some(Key::Submit));
    }

    #[test]
    fn search_lone_escape_and_arrow_sequences_decode_without_losing_input() {
        let mut k = Keys::default();
        k.feed(b"\x12").unwrap();
        assert_eq!(k.pop(), Some(Key::Search));

        k.feed(b"\x1b").unwrap();
        assert!(k.lone_escape());
        k.flush_escape().unwrap();
        assert!(k.lone_escape());
        assert_eq!(k.pop(), Some(Key::Escape));
        k.feed(b"x").unwrap();
        assert_eq!(k.pop(), Some(Key::Insert("x".into())));
        assert_eq!(k.pop(), None);

        let mut direct = Keys::default();
        direct.feed(b"\x1bx").unwrap();
        assert_eq!(direct.pop(), Some(Key::Escape));
        assert_eq!(direct.pop(), Some(Key::Insert("x".into())));

        k.feed(b"\x1b[A").unwrap();
        assert_eq!(k.pop(), Some(Key::Older));
        k.feed(b"\x1b[200~let x\x1b[201~").unwrap();
        assert_eq!(k.pop(), Some(Key::Paste("let x".into())));
    }

    #[test]
    fn lone_escape_timeout_keeps_pending_paste_opener_and_never_submits() {
        let mut k = Keys::default();
        k.feed(b"\x1b").unwrap();
        assert!(k.lone_escape());
        k.flush_escape().unwrap();
        assert_eq!(k.pop(), Some(Key::Escape));
        assert!(k.lone_escape());
        k.feed(b"[200~6 * 7\r\x1b[201~").unwrap();
        assert_eq!(k.pop(), Some(Key::Paste("6 * 7\r".into())));
        assert_eq!(k.pop(), None);

        k.feed(b"\x1b").unwrap();
        k.flush_escape().unwrap();
        k.flush_escape().unwrap();
        assert_eq!(k.pop(), Some(Key::Escape));
        assert_eq!(k.pop(), None);
        k.feed(b"x").unwrap();
        assert_eq!(k.pop(), Some(Key::Insert("x".into())));
        assert_eq!(k.pop(), None);

        k.feed(b"\x1b").unwrap();
        k.flush_escape().unwrap();
        assert_eq!(k.pop(), Some(Key::Escape));
        k.feed(b"\x1b").unwrap();
        k.flush_escape().unwrap();
        assert_eq!(k.pop(), Some(Key::Escape));
        assert_eq!(k.pop(), None);
    }

    #[test]
    fn lone_escape_timeout_does_not_swallow_literal_escape_prefixed_input() {
        let mut k = Keys::default();
        k.feed(b"\x1b").unwrap();
        k.flush_escape().unwrap();
        assert_eq!(k.pop(), Some(Key::Escape));
        k.feed(b"[1, 2]").unwrap();
        assert_eq!(k.pop(), Some(Key::Insert("[1, 2]".into())));
        assert_eq!(k.pop(), None);

        let mut list = Keys::default();
        list.feed(b"\x1b").unwrap();
        list.flush_escape().unwrap();
        assert_eq!(list.pop(), Some(Key::Escape));
        list.feed(b"[A]").unwrap();
        assert_eq!(list.pop(), Some(Key::Insert("[A]".into())));
        assert_eq!(list.pop(), None);

        let mut word = Keys::default();
        word.feed(b"\x1b").unwrap();
        word.flush_escape().unwrap();
        assert_eq!(word.pop(), Some(Key::Escape));
        word.feed(b"Ok").unwrap();
        assert_eq!(word.pop(), Some(Key::Insert("Ok".into())));
        assert_eq!(word.pop(), None);

        let mut long = Keys::default();
        long.feed(b"\x1b").unwrap();
        long.flush_escape().unwrap();
        assert_eq!(long.pop(), Some(Key::Escape));
        let literal = format!("[{}", "a".repeat(80));
        long.feed(literal.as_bytes()).unwrap();
        let mut inserted = String::new();
        while let Some(Key::Insert(text)) = long.pop() {
            inserted.push_str(&text);
        }
        assert_eq!(inserted, literal);
    }

    #[test]
    fn tab_and_backtab_decode_navigation_keys() {
        let mut keys = Keys::default();
        keys.feed(b"\t").unwrap();
        assert!(matches!(keys.pop(), Some(Key::Tab)));
        let mut keys = Keys::default();
        keys.feed(b"\x1b[Z").unwrap();
        assert!(matches!(keys.pop(), Some(Key::BackTab)));
    }
}
