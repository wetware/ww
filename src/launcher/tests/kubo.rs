use super::*;
use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, TcpStream};

pub(super) struct FilesystemCell {
    pub(super) process: system_capnp::process::Client,
    pub(super) bootstrap_drops: Rc<Cell<u32>>,
    pub(super) cleanup: rpc::CleanupObserver,
}

pub(super) async fn start_directory_cell(
    engine: cell::engine::RuntimeEngine,
    component: Arc<wasmtime::component::Component>,
    tree: Arc<cell::vfs::CidTree>,
    filesystem: cell::FilesystemOwnership,
    cache: cache::CacheMode,
) -> FilesystemCell {
    let (mut lifecycle, process, bootstrap_drops, _, cleanup) = lifecycle_loss_fixture();
    lifecycle.rpc_task.take().unwrap().shutdown();
    let (_epoch, rx) = tokio::sync::watch::channel(authority::Epoch {
        seq: 1,
        head: Vec::new(),
        root: None,
    });
    let readiness = Arc::new(authority::KernelReadyGate::new(rx));
    readiness.bind_generation(1);
    let (builder, mut handles) = Builder::kernel(
        Program::Precompiled(component),
        io::empty(),
        io::sink(),
        io::sink(),
        tree,
        readiness,
        filesystem,
    );
    let mut builder = builder
        .with_runtime_engine(engine)
        .with_args(vec!["native-p3-fixture".into(), "directory".into()])
        .with_cache(cache);
    lifecycle.filesystem_completion = builder.filesystem_completion();
    let finalizer = builder.take_filesystem_finalizer().unwrap();
    tokio::task::spawn_local(rpc::local_tasks::track(finalizer.run()));
    lifecycle.proc = Some(builder.build().await.unwrap());
    let (reader, writer) = handles.take_host_split().unwrap();
    let (rpc, _) = graft::build_child_membrane_rpc(
        reader,
        writer,
        lifecycle.membrane.as_ref().unwrap().clone(),
    );
    lifecycle.rpc_task = Some(rpc);
    tokio::task::spawn_local(lifecycle.run());
    FilesystemCell {
        process,
        bootstrap_drops,
        cleanup,
    }
}

pub(super) async fn receive_request(listener: &TcpListener, path: &str) -> TcpStream {
    let (mut stream, _) = listener.accept().await.unwrap();
    let mut request = Vec::new();
    while !request.windows(4).any(|s| s == b"\r\n\r\n") {
        assert!(stream.read_buf(&mut request).await.unwrap() > 0);
    }
    let request = String::from_utf8(request).unwrap();
    assert_eq!(
        request.lines().next().unwrap(),
        format!("POST /api/v0/{path} HTTP/1.1")
    );
    stream
}

pub(super) fn run_kubo_test<Fut>(
    name: &'static str,
    exercise: impl FnOnce(cell::engine::RuntimeEngine, Arc<wasmtime::component::Component>) -> Fut
        + Send
        + 'static,
) where
    Fut: std::future::Future<Output = ()> + 'static,
{
    let (_shutdown, rx) = tokio::sync::watch::channel(());
    let pool = crate::services::ExecutorPool::new(1, rx, test_filesystem_host());
    let engine = pool.runtime_engine();
    let component = native_kernel_fixture_component(&engine);
    let (result, rx) = oneshot::channel();
    assert!(pool
        .spawn(crate::services::SpawnRequest {
            name: name.into(),
            result_tx: Some(result),
            factory: Box::new(move |_| Box::pin(async move {
                tokio::time::timeout(Duration::from_secs(30), exercise(engine, component))
                    .await
                    .expect(name);
            })),
        })
        .is_ok());
    assert_eq!(rx.blocking_recv().unwrap().unwrap(), 0);
}
