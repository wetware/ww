use super::*;
use clap::{Args, Command, FromArgMatches, Parser};
use std::future::{pending, ready};
use std::io::ErrorKind;
use tokio::io::AsyncWriteExt;

fn parse(operands: &[&str]) -> Result<CompileArgs, clap::Error> {
    let args = CompileArgs::augment_args(Command::new("compile"));
    let matches =
        args.try_get_matches_from(std::iter::once("compile").chain(operands.iter().copied()))?;
    CompileArgs::from_arg_matches(&matches)
}

#[test]
fn private_grammar_selects_one_input_mode_and_output() {
    for (argv, file, wat) in [
        (
            &["hello.glia", "-o", "hello.wasm"][..],
            Some("hello.glia"),
            false,
        ),
        (
            &["--from-wat", "hello.wat", "-o", "hello.wasm"],
            Some("hello.wat"),
            true,
        ),
        (&["--from-wat", "-o", "hello.wasm"], None, true),
    ] {
        let args = parse(argv).unwrap();
        assert_eq!(args.source.file, file.map(PathBuf::from));
        assert_eq!(args.from_wat, wat);
        assert!(
            matches!(args.destination(()), Destination::File(p) if p == std::path::Path::new("hello.wasm"))
        );
    }
    let args = parse(&[]).unwrap();
    assert!(args.source.file.is_none());
    assert!(!args.from_wat);
    assert!(matches!(args.destination(()), Destination::Stdout(_)));
}

#[cfg(unix)]
#[test]
fn registered_compile_accepts_source_and_wat() {
    let parse = |tail: &[&str]| {
        crate::Cli::try_parse_from(
            ["ww", "glia", "compile"]
                .into_iter()
                .chain(tail.iter().copied()),
        )
    };
    assert!(parse(&["hello.glia", "-o", "hello.wasm"]).is_ok());
    assert!(parse(&["--from-wat", "hello.wat", "-o", "hello.wasm"]).is_ok());
    assert!(parse(&["--from-wat"]).is_ok());
    assert!(parse(&["--port", "2026"]).is_ok());
    assert!(parse(&["--port", "0"]).is_err());
    assert!(parse(&["--core"]).is_err());
    assert!(parse(&["one", "two"]).is_err());
}

#[test]
fn rejects_extra_operands_duplicate_flags_and_internal_modes() {
    for argv in [
        &["one", "two"][..],
        &["-o"],
        &["--from-wat", "--from-wat"],
        &["-o", "one", "-o", "two"],
        &["--core"],
        &["--component"],
        &["--from-wat=core"],
    ] {
        assert!(parse(argv).is_err(), "{argv:?}");
    }
    let args = parse(&["--", "-source.glia"]).unwrap();
    assert_eq!(args.source.file, Some("-source.glia".into()));
}

#[tokio::test]
async fn file_never_drains_program_stdin_or_touches_output() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("hello.glia");
    let output = dir.path().join("hello.wasm");
    std::fs::write(&file, [0xff, 0, 10]).unwrap();
    std::fs::write(&output, b"old").unwrap();
    let args = parse(&[file.to_str().unwrap(), "-o", output.to_str().unwrap()]).unwrap();
    let mut stdin = &b"program"[..];
    assert_eq!(
        args.read(&mut stdin, pending()).await.unwrap(),
        [0xff, 0, 10]
    );
    std::fs::remove_file(&file).unwrap();
    assert!(args.read(&mut stdin, pending()).await.is_err());
    std::fs::create_dir(&file).unwrap();
    assert!(args.read(&mut stdin, pending()).await.is_err());
    assert_eq!(stdin, b"program");
    assert_eq!(std::fs::read(output).unwrap(), b"old");
}

#[tokio::test]
async fn exact_limits_require_eof_and_overflow_consumes_one_extra_byte() {
    for (args, limit) in [
        (parse(&[]).unwrap(), SOURCE_LIMIT),
        (parse(&["--from-wat"]).unwrap(), MAX_COMPONENT_BYTES),
    ] {
        let bytes = vec![0x80; limit + 2];
        for len in [0, limit - 1, limit] {
            let mut input = &bytes[..len];
            assert_eq!(
                args.read(&mut input, pending()).await.unwrap(),
                &bytes[..len]
            );
        }
        let mut input = &bytes[..];
        let error = args.read(&mut input, pending()).await.unwrap_err();
        assert!(format!("{error:#}").contains(&format!("exceeds {limit} bytes")));
        assert_eq!(input.len(), 1);
    }
}

#[tokio::test]
async fn oversize_file_uses_the_same_mode_limit() {
    let file = tempfile::NamedTempFile::new().unwrap();
    file.as_file().set_len(SOURCE_LIMIT as u64 + 1).unwrap();
    let path = file.path().to_str().unwrap();
    let mut stdin = tokio::io::empty();
    assert!(parse(&[path])
        .unwrap()
        .read(&mut stdin, pending())
        .await
        .is_err());
    let bytes = parse(&["--from-wat", path])
        .unwrap()
        .read(&mut stdin, pending())
        .await
        .unwrap();
    assert_eq!(bytes.len(), SOURCE_LIMIT + 1);
}

#[cfg(unix)]
#[tokio::test]
async fn piped_wat_is_opaque_and_preserves_fragmented_bytes() {
    let args = parse(&["--from-wat"]).unwrap();
    let bytes = b";; neither parsed nor normalized\r\n\xff\0(component";
    let (mut tx, mut rx) = tokio::net::unix::pipe::pipe().unwrap();
    let send = async {
        for part in bytes.chunks(3) {
            tx.write_all(part).await.unwrap();
            tokio::task::yield_now().await;
        }
        drop(tx);
    };
    let ((), result) = tokio::join!(send, args.read(&mut rx, pending()));
    assert_eq!(result.unwrap(), bytes);
}

#[tokio::test]
async fn interrupt_wins_before_read_and_while_waiting_for_eof() {
    let args = parse(&[]).unwrap();
    let mut stdin = &b"unread"[..];
    let err = args.read(&mut stdin, ready(Ok(()))).await.unwrap_err();
    assert_eq!(
        err.downcast_ref::<io::Error>().unwrap().kind(),
        ErrorKind::Interrupted
    );
    assert_eq!(stdin, b"unread");

    let (mut tx, mut rx) = tokio::io::duplex(4);
    tx.write_all(b"part").await.unwrap();
    let (stop, signal) = tokio::sync::oneshot::channel();
    let read = args.read(&mut rx, async { signal.await.unwrap() });
    tokio::pin!(read);
    assert!(futures::poll!(&mut read).is_pending());
    stop.send(Ok(())).unwrap();
    let err = read.await.unwrap_err();
    assert_eq!(
        err.downcast_ref::<io::Error>().unwrap().kind(),
        ErrorKind::Interrupted
    );
}

#[tokio::test]
async fn failed_read_never_yields_a_partial_input() {
    let args = parse(&[]).unwrap();
    let mut reader = &b"prefix"[..];
    let mut broken = tokio_util::io::StreamReader::new(futures::stream::iter([
        Ok(bytes::Bytes::from_static(b"prefix")),
        Err(io::Error::from(ErrorKind::BrokenPipe)),
    ]));
    let err = args.read(&mut broken, pending()).await.unwrap_err();
    assert_eq!(
        err.downcast_ref::<io::Error>().unwrap().kind(),
        ErrorKind::BrokenPipe
    );
    let err = args
        .read(&mut reader, ready(Err(ErrorKind::Other.into())))
        .await
        .unwrap_err();
    assert_eq!(
        err.downcast_ref::<io::Error>().unwrap().kind(),
        ErrorKind::Other
    );
    assert_eq!(reader, b"prefix");
}

#[tokio::test]
async fn at_limit_waits_for_eof_but_rejects_excess_before_pipe_closes() {
    let args = parse(&[]).unwrap();
    let (mut tx, mut rx) = tokio::io::duplex(SOURCE_LIMIT);
    tx.write_all(&vec![0; SOURCE_LIMIT]).await.unwrap();
    let read = args.read(&mut rx, pending());
    tokio::pin!(read);
    assert!(futures::poll!(&mut read).is_pending());
    tx.write_all(&[1, 2]).await.unwrap();
    let err = read.await.unwrap_err();
    assert!(format!("{err:#}").contains("exceeds"));
}

#[tokio::test]
async fn pre_cancelled_file_does_not_attempt_to_open_missing_input() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("missing.glia");
    let args = parse(&[path.to_str().unwrap()]).unwrap();
    let err = args
        .read(&mut tokio::io::empty(), ready(Ok(())))
        .await
        .unwrap_err();
    assert_eq!(
        err.downcast_ref::<io::Error>().unwrap().kind(),
        ErrorKind::Interrupted
    );
}

#[cfg(unix)]
mod native {
    use super::*;
    use crate::glia_cmd::descriptor::flags as file_flags;
    use std::io::{Read, Write};
    use std::os::fd::AsFd;

    #[tokio::test]
    async fn pipe_returns_exact_bytes_and_restores_blocking_mode() {
        let (reader, mut writer) = io::pipe().unwrap();
        let data = b"(module)\x00\xff\r\n";
        writer.write_all(data).unwrap();
        drop(writer);
        let args = parse(&["--from-wat"]).unwrap();
        let flags = file_flags(&reader).unwrap();
        assert_eq!(flags & libc::O_NONBLOCK, 0);
        assert_eq!(args.read_native(&reader, pending()).await.unwrap(), data);
        assert_eq!(file_flags(&reader).unwrap(), flags);
    }

    #[tokio::test]
    async fn cancelled_read_leaves_no_worker_waiting_for_the_producer() {
        let (mut reader, mut writer) = io::pipe().unwrap();
        let args = parse(&[]).unwrap();
        let flags = file_flags(&reader).unwrap();
        let (stop, signal) = tokio::sync::oneshot::channel();
        {
            let read = args.read_native(&reader, async { signal.await.unwrap() });
            tokio::pin!(read);
            assert!(futures::poll!(&mut read).is_pending());
            stop.send(Ok(())).unwrap();
            let err = read.await.unwrap_err();
            assert_eq!(
                err.downcast_ref::<io::Error>().unwrap().kind(),
                ErrorKind::Interrupted
            );
        }
        assert_eq!(file_flags(&reader).unwrap(), flags);
        writer.write_all(b"next").unwrap();
        drop(writer);
        let mut bytes = vec![];
        reader.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"next");
    }

    #[tokio::test]
    async fn dropping_pending_read_restores_only_the_mode_it_changed() {
        let args = parse(&[]).unwrap();
        let (blocking, _writer) = io::pipe().unwrap();
        let (_tx, nonblocking) = tokio::net::unix::pipe::pipe().unwrap();
        let nonblocking = nonblocking.into_nonblocking_fd().unwrap();
        for reader in [blocking.as_fd(), nonblocking.as_fd()] {
            let flags = file_flags(&reader).unwrap();
            {
                let read = args.read_native(&reader, pending());
                tokio::pin!(read);
                assert!(futures::poll!(&mut read).is_pending());
            }
            assert_eq!(file_flags(&reader).unwrap(), flags);
        }
    }

    #[tokio::test]
    async fn failed_registration_preserves_the_original_descriptor() {
        let (_reader, writer) = io::pipe().unwrap();
        let flags = file_flags(&writer).unwrap();
        let error = parse(&[])
            .unwrap()
            .read_native(&writer, pending())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("register compiler stdin pipe"));
        assert_eq!(file_flags(&writer).unwrap(), flags);
    }

    #[tokio::test]
    async fn redirected_input_obeys_the_bound_and_a_file_operand_bypasses_stdin() {
        let input = tempfile::NamedTempFile::new().unwrap();
        input.as_file().set_len(SOURCE_LIMIT as u64 + 1).unwrap();
        let error = parse(&[])
            .unwrap()
            .read_native(input.as_file(), pending())
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains(&format!("exceeds {SOURCE_LIMIT} bytes")));
        let args = parse(&[input.path().to_str().unwrap(), "--from-wat"]).unwrap();
        let dir = std::fs::File::open(".").unwrap();
        assert_eq!(
            args.read_native(&dir, pending()).await.unwrap().len(),
            SOURCE_LIMIT + 1
        );
    }
}
