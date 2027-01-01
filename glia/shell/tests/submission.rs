#![cfg(feature = "session")]

//! Observe handoffs at the checker boundary. No check or evaluation is
//! implied by consuming a submission here.
use glia_frontend::{DiagnosticKind, Expression, Phrase, SOURCE_BYTES, TOKEN_BUDGET};
use glia_shell::{Error, Mode, Outcome, PasteFraming, Session, State, Submission};

fn session() -> Session {
    Session::new(PasteFraming::Reliable).unwrap()
}

fn append(s: &mut Session, text: &str) {
    let end = s.draft().len();
    s.edit(end..end, text).unwrap();
}

fn enter(s: &mut Session) -> Option<Submission> {
    s.enter(s.draft().len()).unwrap()
}

#[test]
fn one_handoff_per_complete_phrase_including_correction_after_rejection() {
    let mut s = session();
    let mut seen = Vec::new();
    let mut observe = |phrase: &Submission| {
        let (kind, span) = match phrase.parsed().root() {
            Phrase::Definition(d) => ("definition", d.span),
            Phrase::Types(group) => ("types", group[0].span.start..group.last().unwrap().span.end),
            Phrase::Group(group) => ("group", group.span()),
            Phrase::Expression(e) => ("expression", e.span()),
        };
        assert_eq!(span, 0..phrase.source().len());
        seen.push((phrase.ticket().revision(), kind, phrase.source().to_owned()));
    };

    for text in ["let x = 21", "let double x = x * 2", "double x"] {
        append(&mut s, text);
        let phrase = enter(&mut s).unwrap();
        observe(&phrase);
        assert_eq!(s.state(), State::Pending(phrase.ticket()));
        assert_eq!(s.submit().unwrap_err(), Error::Busy);
        assert_eq!(s.enter(0).unwrap_err(), Error::Busy);
        s.finish(phrase, Outcome::Consumed).unwrap();
        assert!(enter(&mut s).is_none());
    }

    append(&mut s, "double )");
    let Error::Parse(d) = s.submit().unwrap_err() else {
        panic!()
    };
    assert_eq!(d.span, 7..8);
    assert_eq!(s.draft(), "double )");
    s.edit(7..8, "()").unwrap();
    let phrase = s.submit().unwrap().unwrap();
    observe(&phrase);
    // Inject a pre-start rejection at the boundary. No type checker is simulated.
    s.finish(phrase, Outcome::Rejected).unwrap();
    assert_eq!(s.draft(), "double ()");
    s.edit(7..9, "x").unwrap();
    let phrase = s.submit().unwrap().unwrap();
    observe(&phrase);
    s.finish(phrase, Outcome::Consumed).unwrap();
    append(&mut s, "let rec f n = g n and g n = n");
    let phrase = enter(&mut s).unwrap();
    observe(&phrase);
    s.finish(phrase, Outcome::Consumed).unwrap();
    assert_eq!(
        seen,
        [
            (1, "definition", "let x = 21".into()),
            (2, "definition", "let double x = x * 2".into()),
            (3, "expression", "double x".into()),
            (4, "expression", "double ()".into()),
            (5, "expression", "double x".into()),
            (6, "group", "let rec f n = g n and g n = n".into()),
        ]
    );
}

#[test]
fn newline_extends_a_complete_prefix_and_edits_do_not_leave_multiline() {
    let mut s = session();
    append(&mut s, "let x = 21");
    s.newline(10).unwrap();
    append(&mut s, "in x");
    assert_eq!(s.mode(), Mode::Multiline);
    assert!(enter(&mut s).is_none());
    let phrase = s.submit().unwrap().unwrap();
    assert_eq!(phrase.source(), "let x = 21\nin x\n");
    let Phrase::Expression(expr) = phrase.parsed().root() else {
        panic!()
    };
    assert!(matches!(expr.kind(), Expression::Let(..)));
    s.finish(phrase, Outcome::Rejected).unwrap();
    s.edit(10..s.draft().len(), "").unwrap();
    assert_eq!(s.draft(), "let x = 21");
    assert!(enter(&mut s).is_none());
    assert_eq!(s.draft(), "let x = 21\n");
    assert_eq!(s.cancel(), None);
    assert_eq!(s.mode(), Mode::SingleLine);
}

#[test]
fn only_unexpected_eof_on_automatic_enter_requests_continuation() {
    let mut s = session();
    append(&mut s, "x +");
    let Error::Parse(d) = s.submit().unwrap_err() else {
        panic!()
    };
    assert_eq!(d.span, 3..3);
    assert_eq!(s.draft(), "x +");
    assert!(enter(&mut s).is_none());
    assert_eq!(s.draft(), "x +\n");
    assert_eq!(s.mode(), Mode::Multiline);
    append(&mut s, "2");
    assert!(enter(&mut s).is_none());
    let phrase = s.submit().unwrap().unwrap();
    assert_eq!(phrase.source(), "x +\n2\n");
    s.finish(phrase, Outcome::Consumed).unwrap();

    for (text, kind, span) in [
        ("1 ) +", DiagnosticKind::Syntax, 2..3),
        ("1 ⚗", DiagnosticKind::Syntax, 2..5),
    ] {
        append(&mut s, text);
        let Error::Parse(d) = s.enter(text.len()).unwrap_err() else {
            panic!()
        };
        assert_eq!((d.kind, d.span), (kind, span));
        assert_eq!(s.draft(), text);
        assert_eq!(s.mode(), Mode::SingleLine);
        assert_eq!(s.cancel(), None);
    }
}

#[test]
fn continuation_newlines_indent_incomplete_and_multiline_drafts() {
    let mut s = session();
    append(&mut s, "let result = if true then");
    assert!(enter(&mut s).is_none());
    assert_eq!(s.draft(), "let result = if true then\n  ");
    assert_eq!(s.mode(), Mode::Multiline);
    append(&mut s, "21 else 22");
    let phrase = s.submit().unwrap().unwrap();
    assert!(matches!(phrase.parsed().root(), Phrase::Definition(_)));
    s.finish(phrase, Outcome::Consumed).unwrap();

    let mut s = session();
    append(&mut s, "let result =");
    assert!(enter(&mut s).is_none());
    assert_eq!(s.draft(), "let result =\n  ");
    append(&mut s, "21");
    let phrase = s.submit().unwrap().unwrap();
    assert_eq!(phrase.source(), "let result =\n  21");
    s.finish(phrase, Outcome::Consumed).unwrap();

    let mut s = session();
    append(&mut s, "match Some 1 {");
    s.newline(14).unwrap();
    assert_eq!(s.draft(), "match Some 1 {\n  ");
    append(&mut s, "case Some x -> x");
    s.newline(s.draft().len()).unwrap();
    assert_eq!(s.draft(), "match Some 1 {\n  case Some x -> x\n  ");

    let mut s = session();
    s.paste(0..0, "  }").unwrap();
    s.newline(3).unwrap();
    assert_eq!(s.draft(), "  }\n");
}

#[test]
fn handoff_preserves_exact_magnitudes_for_contextual_checking() {
    let mut s = session();
    for (text, negative, magnitude) in [
        ("2147483648", false, Some(2147483648)),
        ("-0", true, Some(0)),
        ("18446744073709551615", false, Some(u64::MAX)),
        ("18446744073709551616", false, None),
    ] {
        append(&mut s, text);
        let phrase = enter(&mut s).unwrap();
        let Phrase::Expression(expr) = phrase.parsed().root() else {
            panic!()
        };
        assert_eq!(expr.span(), 0..text.len());
        assert!(
            matches!(expr.kind(), Expression::Magnitude { negative: sign, magnitude: n } if sign == negative && n == magnitude)
        );
        s.finish(phrase, Outcome::Consumed).unwrap();
    }
}

#[test]
fn paste_is_data_and_the_parser_consumes_exactly_one_whole_root() {
    let mut s = session();
    for block in [
        "let x = 21\nlet y = )",
        "let x = 21\nlet y = 22",
        "let x = 21\ny : i32",
        "1\x1bs\x03\r\n",
    ] {
        s.paste(0..0, block).unwrap();
        assert_eq!(s.draft(), block);
        assert_eq!(s.mode(), Mode::Multiline);
        assert!(matches!(s.submit(), Err(Error::Parse(_))));
        assert_eq!(s.draft(), block);
        assert_eq!(s.cancel(), None);
    }
    s.paste(0..0, "1\n2").unwrap();
    let phrase = s.submit().unwrap().unwrap();
    assert_eq!(phrase.ticket().revision(), 1);
    let Phrase::Expression(expr) = phrase.parsed().root() else {
        panic!()
    };
    assert!(matches!(expr.kind(), Expression::Apply(..)));
    assert_eq!(&phrase.source()[expr.span()], "1\n2");
    s.finish(phrase, Outcome::Consumed).unwrap();

    s.paste(0..0, "let main () = ()").unwrap();
    assert!(enter(&mut s).is_none());
    let phrase = s.submit().unwrap().unwrap();
    assert!(matches!(phrase.parsed().root(), Phrase::Definition(_)));
    s.finish(phrase, Outcome::Consumed).unwrap();
    // Rewriting the draft with a line break restores multiline editing.
    s.edit(0..0, "let main () = ()\n").unwrap();
    s.edit(0..s.draft().len(), "x").unwrap();
    assert!(enter(&mut s).is_none());
    assert_eq!(s.cancel(), None);
}

#[test]
fn unframed_input_always_requires_explicit_submit_after_reset() {
    let mut s = Session::new(PasteFraming::Unreliable).unwrap();
    append(&mut s, "  ");
    assert!(s.submit().unwrap().is_none());
    assert!(s.draft().is_empty());
    for outcome in [Outcome::Consumed, Outcome::CancelledBeforeStart] {
        assert_eq!(s.mode(), Mode::Multiline);
        append(&mut s, "21");
        assert!(enter(&mut s).is_none());
        assert_eq!(s.draft(), "21\n");
        let phrase = s.submit().unwrap().unwrap();
        assert_eq!(phrase.source(), "21\n");
        s.finish(phrase, outcome).unwrap();
    }
    append(&mut s, "x");
    assert_eq!(s.cancel(), None);
    assert_eq!(s.mode(), Mode::Multiline);
    append(&mut s, "x");
    assert!(enter(&mut s).is_none());
    assert_eq!(s.close(), None);
    assert!(s.draft().is_empty());
    assert_eq!(s.submit().unwrap_err(), Error::Closed);
}

#[test]
fn cancel_is_a_single_request_and_blocks_edits_until_settled() {
    let mut s = session();
    for outcome in [Outcome::CancelledBeforeStart, Outcome::Consumed] {
        append(&mut s, "perform tick 1");
        let phrase = enter(&mut s).unwrap();
        let ticket = phrase.ticket();
        assert_eq!(s.cancel(), Some(ticket));
        assert_eq!(s.state(), State::Cancelling(ticket));
        assert_eq!(s.cancel(), None);
        assert_eq!(s.paste(0..0, "x"), Err(Error::Busy));
        assert_eq!(s.eof(0), Err(Error::Busy));
        assert_eq!(s.submit().unwrap_err(), Error::Busy);
        assert_eq!(phrase.source(), "perform tick 1");
        s.finish(phrase, outcome).unwrap();
        assert_eq!(s.state(), State::Editing);
        assert!(enter(&mut s).is_none());
    }
    // A settled cancellation leaves the draft cleared and no retry.
    assert!(s.draft().is_empty());
    assert!(enter(&mut s).is_none());
}

#[test]
fn equal_revisions_in_two_sessions_do_not_authorize_foreign_or_late_replies() {
    let mut a = session();
    let mut b = session();
    append(&mut a, "1");
    append(&mut b, "2");
    let first = enter(&mut a).unwrap();
    let second = enter(&mut b).unwrap();
    assert_eq!(first.ticket().revision(), second.ticket().revision());
    assert_ne!(first.ticket(), second.ticket());
    let first = b.finish(first, Outcome::Rejected).unwrap_err();
    assert_eq!(b.state(), State::Pending(second.ticket()));
    assert_eq!(a.close(), Some(first.ticket()));
    assert_eq!(a.close(), None);
    assert!(a.finish(first, Outcome::Rejected).is_err());
    assert_eq!(a.state(), State::Closed);
    assert!(a.draft().is_empty());
    assert_eq!(a.edit(0..0, "1"), Err(Error::Closed));
    b.finish(second, Outcome::Consumed).unwrap();
    assert!(b.draft().is_empty());

    b.edit(0..0, "2").unwrap();
    let lost = b.submit().unwrap().unwrap();
    let ticket = lost.ticket();
    drop(lost);
    assert_eq!(b.submit().unwrap_err(), Error::Busy);
    assert_eq!(b.cancel(), Some(ticket));
    assert_eq!(b.close(), None);
    assert_eq!(b.state(), State::Closed);
}

#[test]
fn eof_key_deletes_a_scalar_or_closes_an_empty_prompt() {
    let mut s = session();
    append(&mut s, "1⚗2");
    assert_eq!(s.eof(2), Err(Error::InvalidRange));
    assert_eq!(s.enter(2).unwrap_err(), Error::InvalidRange);
    assert_eq!(s.draft(), "1⚗2");
    s.eof(1).unwrap();
    s.eof(2).unwrap();
    assert_eq!(s.draft(), "12");
    s.newline(1).unwrap();
    assert_eq!(s.draft(), "1\n2");
    assert_eq!(s.cancel(), None);
    s.eof(0).unwrap();
    assert_eq!(s.state(), State::Closed);
    assert_eq!(s.enter(0).unwrap_err(), Error::Closed);
}

#[test]
fn failed_edits_cannot_submit_a_surviving_prefix() {
    let mut s = session();
    let full = format!("{}2", " ".repeat(SOURCE_BYTES - 1));
    append(&mut s, &full);
    assert_eq!(
        s.edit(SOURCE_BYTES..SOURCE_BYTES, "1"),
        Err(Error::SourceLimit)
    );
    assert_eq!(s.mode(), Mode::Multiline);
    assert_eq!(s.enter(SOURCE_BYTES).unwrap_err(), Error::SourceLimit);
    assert_eq!(s.draft(), full);
    s.edit(0..SOURCE_BYTES - 1, "").unwrap();
    assert!(enter(&mut s).is_none());
    assert_eq!(s.draft(), "2\n");
    assert_eq!(s.cancel(), None);

    append(&mut s, "1");
    assert_eq!(s.paste(1..1, &full), Err(Error::SourceLimit));
    assert_eq!(s.draft(), "1");
    assert!(enter(&mut s).is_none());
    assert_eq!(s.cancel(), None);
    append(&mut s, "⚗");
    assert_eq!(s.edit(1..2, "2"), Err(Error::InvalidRange));
    assert_eq!(s.draft(), "⚗");
    assert_eq!(s.cancel(), None);

    let too_many = format!("{}1", "-".repeat(TOKEN_BUDGET));
    append(&mut s, &too_many);
    let Error::Parse(d) = s.enter(too_many.len()).unwrap_err() else {
        panic!()
    };
    assert_eq!(d.kind, DiagnosticKind::TokenLimit);
    assert_eq!(s.draft(), too_many);
    assert_eq!(s.mode(), Mode::SingleLine);
}
