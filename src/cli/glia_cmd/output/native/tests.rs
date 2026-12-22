use super::*;
use crate::glia_cmd::descriptor::flags;
use std::future::{pending, ready};
use std::io::Read;
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(5);

fn pipe() -> (io::PipeReader, io::PipeWriter) {
    // macOS changes F_GETFL on the first write even without F_SETFL.
    // Establish the baseline after a round trip, then compare all flags.
    let (mut reader, mut writer) = io::pipe().unwrap();
    writer.write_all(&[1]).unwrap();
    reader.read_exact(&mut [0]).unwrap();
    (reader, writer)
}

#[tokio::test]
async fn stalled_pipe_cancels_with_reader_open_and_never_replays_a_prefix() {
    use tokio::io::AsyncReadExt;
    let (rx, writer) = pipe();
    let mut reader = tokio::net::unix::pipe::Receiver::from_owned_fd(rx.into()).unwrap();
    let original = flags(&writer).unwrap();
    let (stop, signal) = oneshot::channel();
    let mut interrupt = std::pin::pin!(async { signal.await.unwrap() });
    let bytes = (0..=255)
        .cycle()
        .take(cell::sched::MAX_COMPONENT_BYTES)
        .collect::<Vec<_>>();
    let mut received = vec![0; 1];
    {
        let mut write = std::pin::pin!(deliver(
            super::super::tests::Accepted(bytes.clone()),
            Destination::Stdout(&writer),
            interrupt.as_mut(),
        ));
        // Read one byte to prove the transfer began, then withhold all progress.
        tokio::select! {
            result = &mut write => panic!("write finished early: {result:?}"),
            result = timeout(LIMIT, reader.read_exact(&mut received)) => {result.unwrap().unwrap();}
        }
        assert_ne!(flags(&writer).unwrap() & libc::O_NONBLOCK, 0);
        stop.send(Ok(())).unwrap();
        assert!(matches!(
            timeout(LIMIT, write).await.unwrap(),
            Err(Failure::Cancelled)
        ));
    }
    assert_eq!(flags(&writer).unwrap(), original);
    drop(writer);
    timeout(LIMIT, reader.read_to_end(&mut received))
        .await
        .unwrap()
        .unwrap();
    assert!(received.len() < bytes.len());
    assert_eq!(received, &bytes[..received.len()]);
}

#[tokio::test]
async fn stream_restores_mode_on_success_disconnect_and_drop() {
    for nonblocking in [true, false] {
        let (mut reader, writer) = pipe();
        let _mode = nonblocking.then(|| Mode::nonblocking(writer.as_fd()).unwrap());
        let original = flags(&writer).unwrap();
        let mut interrupt = std::pin::pin!(pending());
        stream(&writer, vec![0, 255], interrupt.as_mut())
            .await
            .unwrap();
        assert_eq!(flags(&writer).unwrap(), original);
        let mut buf = [0; 2];
        reader.read_exact(&mut buf).unwrap();
        assert_eq!(buf, [0, 255]);
        {
            let mut write = std::pin::pin!(stream(&writer, vec![0; 1 << 23], interrupt.as_mut()));
            assert!(futures::poll!(write.as_mut()).is_pending());
        }
        assert_eq!(flags(&writer).unwrap(), original);
        drop(reader);
        assert!(matches!(
            timeout(LIMIT, stream(&writer, vec![1], interrupt.as_mut()))
                .await
                .unwrap(),
            Err(Failure::Transfer(_))
        ));
        assert_eq!(flags(&writer).unwrap(), original);
    }
}

#[tokio::test]
async fn already_interrupted_worker_does_not_start() {
    let interrupt = std::pin::pin!(ready(Ok(())));
    assert!(matches!(
        blocking(interrupt, |_| panic!("started after interrupt")).await,
        Err(Failure::Cancelled)
    ));
}

#[tokio::test]
async fn interruption_joins_blocking_worker_and_respects_commit() {
    use super::super::{commit, NamedTempFile};
    for committed in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hello.wasm");
        std::fs::write(&path, b"old").unwrap();
        let output = path.clone();
        let (stop, signal) = oneshot::channel();
        let (gate, started) = oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let interrupt = std::pin::pin!(async { signal.await.unwrap() });
        let mut job = std::pin::pin!(blocking(interrupt, move |cancel| {
            let mut file = NamedTempFile::new_in(output.parent().unwrap()).unwrap();
            transfer(&mut file, b"new", cancel)?;
            let pause = || {
                gate.send(cancel.clone()).unwrap();
                wait.recv_timeout(LIMIT).unwrap();
            };
            if committed {
                commit(file, &output, cancel)?;
                pause();
                Ok(())
            } else {
                pause();
                commit(file, &output, cancel)
            }
        }));
        assert!(futures::poll!(job.as_mut()).is_pending());
        let token = timeout(LIMIT, started).await.unwrap().unwrap();
        stop.send(Ok(())).unwrap();
        assert!(futures::poll!(job.as_mut()).is_pending());
        assert!(token.is_cancelled());
        release.send(()).unwrap();
        let result = timeout(LIMIT, job).await.unwrap();
        if committed {
            result.unwrap();
            assert_eq!(std::fs::read(path).unwrap(), b"new");
        } else {
            assert!(matches!(result, Err(Failure::Cancelled)));
            assert_eq!(std::fs::read(path).unwrap(), b"old");
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
