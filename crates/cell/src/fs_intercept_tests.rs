//! Tests call the P3 interceptor with a real resource table and WASI descriptors.
use super::*;
use crate::vfs::test_blocks::{cid as block_cid, directory};
use cid::Cid;
use std::collections::HashMap;
use std::sync::Mutex;
use wasmtime::component::ResourceTable;
use wasmtime::{Config, Engine, Store};
use wasmtime_wasi::filesystem::Descriptor;
use wasmtime_wasi::{FsPerms, WasiCtx, WasiCtxBuilder};

type Fd = Resource<Descriptor>;
const NESTED: &str = "bafkreiaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const DEEPER: &str = "bafkreibaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SIBLING: &str = "bafkreicaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

struct Harness {
    wasi: WasiCtx,
    table: ResourceTable,
    cache: Option<Arc<cache::CacheMode>>,
    pinner: Arc<CountingPinner>,
    tree: Option<Arc<CidTree>>,
    resources: Arc<cache::CellResources>,
    descriptors: DescriptorContexts,
    filesystem_scope: cache::FsScope,
    _filesystem_owner: cache::FsOwner,
    _filesystem_finalizer: cache::FsFinalizer,
    _host_owner: cache::HostFsOwner,
    blocks: BlockFixture,
    staging: tempfile::TempDir,
    scratch: tempfile::TempDir,
}

fn wasi_view(state: &mut Harness) -> WasiFilesystemCtxView<'_> {
    WasiFilesystemCtxView {
        ctx: state.wasi.filesystem(),
        table: &mut state.table,
    }
}
impl FilesystemHostState for Harness {
    fn intercepted_filesystem(&mut self) -> IpfsFilesystemView<'_> {
        IpfsFilesystemView {
            ctx: self.wasi.filesystem(),
            table: &mut self.table,
            cache_mode: &self.cache,
            cid_tree: &self.tree,
            filesystem_resources: &self.resources,
            filesystem_scope: &self.filesystem_scope,
            descriptors: &mut self.descriptors,
        }
    }
    fn wasi_filesystem_getter() -> for<'a> fn(&'a mut Self) -> WasiFilesystemCtxView<'a> {
        wasi_view
    }
    fn wasi_filesystem_access(
        store: wasmtime::StoreContextMut<'_, Self>,
    ) -> Access<'_, Self, WasiFilesystem> {
        Access::new(store, |state| wasi_view(state))
    }
}

/// A Kubo block endpoint serving the image used by descriptor tests.
struct BlockFixture {
    root: Cid,
    nested: Cid,
    deeper: Cid,
    sibling: Cid,
    client: ipfs::HttpClient,
    blocks: Arc<Mutex<HashMap<Cid, Vec<u8>>>>,
    requests: Arc<Mutex<Vec<Cid>>>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for BlockFixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn directory_block(
    blocks: &mut HashMap<Cid, Vec<u8>>,
    contents: &[u8],
    dirs: &[(&str, (Cid, u64))],
) -> (Cid, u64) {
    let file = block_cid(0x55, contents);
    blocks.insert(file, contents.to_vec());
    let mut links = vec![("child", file, contents.len() as u64)];
    links.extend(dirs.iter().map(|(name, (cid, size))| (*name, *cid, *size)));
    let (cid, bytes) = directory(&links);
    let size = bytes.len() as u64 + links.iter().map(|(_, _, size)| size).sum::<u64>();
    blocks.insert(cid, bytes);
    (cid, size)
}

async fn receive_request(listener: &tokio::net::TcpListener) -> (tokio::net::TcpStream, String) {
    use tokio::io::{AsyncBufReadExt, BufReader};
    let (mut socket, _) = listener.accept().await.unwrap();
    let mut reader = BufReader::new(&mut socket);
    let mut request = String::new();
    reader.read_line(&mut request).await.unwrap();
    let mut header = String::new();
    loop {
        header.clear();
        assert!(reader.read_line(&mut header).await.unwrap() > 0);
        if header == "\r\n" {
            return (socket, request);
        }
    }
}

impl BlockFixture {
    async fn new() -> Self {
        use tokio::io::AsyncWriteExt;
        let mut blocks = HashMap::new();
        let deeper = directory_block(&mut blocks, b"deeper", &[]);
        let sibling = directory_block(&mut blocks, b"sibling", &[]);
        let nested = directory_block(&mut blocks, b"nested", &[("deeper", deeper)]);
        let root = directory_block(
            &mut blocks,
            b"root",
            &[("nested", nested), ("sibling", sibling)],
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = ipfs::HttpClient::new(format!("http://{}", listener.local_addr().unwrap()));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let blocks = Arc::new(Mutex::new(blocks));
        let served = Arc::clone(&blocks);
        let recorded = Arc::clone(&requests);
        let server = tokio::spawn(async move {
            loop {
                let (mut socket, line) = receive_request(&listener).await;
                let cid: Cid = line
                    .strip_prefix("POST /api/v0/block/get?arg=")
                    .unwrap()
                    .split_whitespace()
                    .next()
                    .unwrap()
                    .parse()
                    .unwrap();
                recorded.lock().unwrap().push(cid);
                let body = served.lock().unwrap()[&cid].clone();
                let headers = format!(
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                socket.write_all(headers.as_bytes()).await.unwrap();
                socket.write_all(&body).await.unwrap();
            }
        });
        Self {
            root: root.0,
            nested: nested.0,
            deeper: deeper.0,
            sibling: sibling.0,
            client,
            blocks,
            requests,
            server,
        }
    }
}

async fn harness() -> (Store<Harness>, u32, u32) {
    harness_with_limits(cache::CellLimits::default()).await
}

async fn harness_with_limits(limits: cache::CellLimits) -> (Store<Harness>, u32, u32) {
    let staging = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let blocks = BlockFixture::new().await;
    let (host_owner, host) = cache::HostFsOwner::start(
        tokio::runtime::Handle::current(),
        cache::HostLimits::default(),
    )
    .unwrap();
    let resources = cache::CellResources::new(Arc::clone(&host), limits);
    let (filesystem_scope, filesystem_owner, filesystem_finalizer, _) =
        host.try_filesystem_scope().unwrap();
    let tree = Arc::new(CidTree::new(
        blocks.root,
        blocks.client.clone(),
        staging.path().into(),
        Arc::clone(&host),
        filesystem_scope.clone(),
    ));
    let mut builder = WasiCtxBuilder::new();
    install_native_filesystem_hook(
        &mut builder,
        Arc::clone(&resources),
        filesystem_scope.clone(),
    );
    builder
        .preopened_dir(staging.path(), "/", FsPerms::ReadOnly)
        .unwrap()
        .preopened_dir(scratch.path(), "/tmp", FsPerms::ReadWrite)
        .unwrap();
    let pinner = Arc::new(CountingPinner::default());
    let setup_logical = resources.try_logical_io().unwrap();
    let setup = host
        .try_cleanup_transaction(setup_logical, &[&filesystem_scope])
        .unwrap();
    let cache = Some(Arc::new(cache::CacheMode::Isolated(
        cache::IsolatedPinset::new(pinner.clone(), filesystem_scope.clone(), &setup)
            .await
            .unwrap(),
    )));
    drop(setup);
    let mut state = Harness {
        wasi: builder.build(),
        table: ResourceTable::new(),
        cache,
        pinner,
        tree: Some(tree),
        resources,
        descriptors: DescriptorContexts::default(),
        filesystem_scope,
        _filesystem_owner: filesystem_owner,
        _filesystem_finalizer: filesystem_finalizer,
        _host_owner: host_owner,
        blocks,
        staging,
        scratch,
    };
    let dirs = p3_preopens::Host::get_directories(&mut state.intercepted_filesystem()).unwrap();
    let root = dirs.iter().find(|(_, path)| path == "/").unwrap().0.rep();
    let tmp = dirs
        .iter()
        .find(|(_, path)| path == "/tmp")
        .unwrap()
        .0
        .rep();
    let mut config = Config::new();
    config.wasm_component_model_async(true);
    let engine = Engine::new(&config).unwrap();
    (Store::new(&engine, state), root, tmp)
}

fn test_tree(
    store: &Store<Harness>,
    root: cid::Cid,
    ipfs: ipfs::HttpClient,
    staging: std::path::PathBuf,
) -> Arc<CidTree> {
    Arc::new(CidTree::new(
        root,
        ipfs,
        staging,
        Arc::clone(store.data().resources.host()),
        store.data().filesystem_scope.clone(),
    ))
}
async fn open(
    store: &mut Store<Harness>,
    base: u32,
    path: &str,
    of: p3_types::OpenFlags,
    df: p3_types::DescriptorFlags,
) -> Result<Fd, p3_types::ErrorCode> {
    store
        .run_concurrent(async |access| {
            let access = access.with_getter::<IpfsFilesystem>(Harness::intercepted_filesystem);
            <IpfsFilesystem as p3_types::HostDescriptorWithStore<Harness>>::open_at(
                &access,
                Resource::new_borrow(base),
                p3_types::PathFlags::empty(),
                path.into(),
                of,
                df,
            )
            .await
            .map_err(|e| e.downcast().expect("filesystem error"))
        })
        .await
        .unwrap()
}
async fn read_open(
    store: &mut Store<Harness>,
    base: u32,
    path: &str,
) -> Result<Fd, p3_types::ErrorCode> {
    open(
        store,
        base,
        path,
        p3_types::OpenFlags::empty(),
        p3_types::DescriptorFlags::READ,
    )
    .await
}

async fn get_type(
    store: &mut Store<Harness>,
    descriptor: u32,
) -> Result<p3_types::DescriptorType, p3_types::ErrorCode> {
    store
        .run_concurrent(async |access| {
            let access = access.with_getter::<IpfsFilesystem>(Harness::intercepted_filesystem);
            <IpfsFilesystem as p3_types::HostDescriptorWithStore<Harness>>::get_type(
                &access,
                Resource::new_borrow(descriptor),
            )
            .await
            .map_err(|error| error.downcast().expect("filesystem error"))
        })
        .await
        .unwrap()
}

fn install_read_only(store: &mut Store<Harness>, path: &std::path::Path) -> Fd {
    let state = store.data_mut();
    open_read_only_path(
        path,
        None,
        Arc::clone(&state.resources),
        state.filesystem_scope.clone(),
    )
    .unwrap()
    .install(&mut state.table)
    .unwrap()
}

async fn get_flags(
    store: &mut Store<Harness>,
    descriptor: u32,
) -> Result<p3_types::DescriptorFlags, p3_types::ErrorCode> {
    store
        .run_concurrent(async |access| {
            let access = access.with_getter::<IpfsFilesystem>(Harness::intercepted_filesystem);
            <IpfsFilesystem as p3_types::HostDescriptorWithStore<Harness>>::get_flags(
                &access,
                Resource::new_borrow(descriptor),
            )
            .await
            .map_err(|error| error.downcast().expect("filesystem error"))
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn directory_type_is_constant_but_file_queries_and_identity_stay_charged() {
    let (mut store, root, tmp) = harness_with_limits(cache::CellLimits::new(1).unwrap()).await;
    let limited = Arc::clone(&store.data().resources);

    let file_path = store.data().scratch.path().join("type-probe");
    std::fs::write(&file_path, b"probe").unwrap();
    let file = install_read_only(&mut store, &file_path);
    let held = limited.try_logical_io().unwrap();

    assert_error(
        read_open(&mut store, root, "child").await,
        p3_types::ErrorCode::Busy,
    );
    assert_error(
        open(
            &mut store,
            root,
            "child",
            p3_types::OpenFlags::CREATE,
            p3_types::DescriptorFlags::READ,
        )
        .await,
        p3_types::ErrorCode::NotPermitted,
    );
    assert_error(
        read_open(&mut store, root, "../child").await,
        p3_types::ErrorCode::Invalid,
    );
    assert_eq!(
        store
            .data()
            .pinner
            .0
            .load(std::sync::atomic::Ordering::SeqCst),
        0,
        "rejected virtual admission must not begin resolution or materialization"
    );

    assert!(matches!(
        get_type(&mut store, root).await.unwrap(),
        p3_types::DescriptorType::Directory
    ));
    assert_error(
        get_type(&mut store, file.rep()).await,
        p3_types::ErrorCode::Busy,
    );
    assert_error(
        get_flags(&mut store, file.rep()).await,
        p3_types::ErrorCode::Busy,
    );

    let identity = store
        .run_concurrent(async |access| {
            let access = access.with_getter::<IpfsFilesystem>(Harness::intercepted_filesystem);
            <IpfsFilesystem as p3_types::HostDescriptorWithStore<Harness>>::is_same_object(
                &access,
                Resource::new_borrow(root),
                Resource::new_borrow(tmp),
            )
            .await
        })
        .await
        .unwrap();
    let error = identity.expect_err("identity rejection must remain a typed host error");
    assert!(matches!(
        error.downcast_ref::<FilesystemOperationError>(),
        Some(FilesystemOperationError::Rejected)
    ));

    drop(held);
    assert!(matches!(
        get_type(&mut store, file.rep()).await.unwrap(),
        p3_types::DescriptorType::RegularFile
    ));
}

#[tokio::test]
async fn alias_root_routes_through_own_tree() {
    let (mut store, _, _) = harness().await;
    let cid = store.data().blocks.nested;
    let alias = cid
        .to_string_of_base(cid::multibase::Base::Base58Btc)
        .unwrap();
    let tree = test_tree(
        &store,
        ipfs::cid_identity::parse_cid(&alias).unwrap(),
        store.data().blocks.client.clone(),
        store.data().staging.path().into(),
    );
    store.data_mut().tree = Some(tree);
    let dirs =
        p3_preopens::Host::get_directories(&mut store.data_mut().intercepted_filesystem()).unwrap();
    let root = dirs.iter().find(|(_, path)| path == "/").unwrap().0.rep();
    for spelling in [cid.to_string(), alias] {
        let path = format!("ipfs/{spelling}/deeper");
        assert!(matches!(
            store
                .data_mut()
                .intercepted_filesystem()
                .route_open(&Resource::new_borrow(root), &path)
                .unwrap(),
            OpenRoute::CidTree(_, _)
        ));
        let directory = read_open(&mut store, root, &path).await.unwrap();
        assert_eq!(
            store.data().descriptors.directories[&directory.rep()].path,
            "deeper"
        );
    }
    assert!(matches!(
        store
            .data_mut()
            .intercepted_filesystem()
            .route_open(
                &Resource::new_borrow(root),
                &format!("ipfs/{SIBLING}/child")
            )
            .unwrap(),
        OpenRoute::Ipfs(_)
    ));
}

#[tokio::test]
async fn slash_bearing_bare_alias_does_not_change_single_segment_path_grammar() {
    let (mut store, _, _) = harness().await;
    let cid = cid::Cid::new_v1(
        0x55,
        cid::multihash::Multihash::<64>::wrap(0x12, &[255; 32]).unwrap(),
    );
    let alias = cid.to_string_of_base(cid::multibase::Base::Base64).unwrap();
    assert!(alias.contains('/'));
    assert_eq!(ipfs::cid_identity::parse_cid(&alias).unwrap(), cid);

    let tree = test_tree(
        &store,
        cid,
        store.data().blocks.client.clone(),
        store.data().staging.path().into(),
    );
    store.data_mut().tree = Some(tree);
    let dirs =
        p3_preopens::Host::get_directories(&mut store.data_mut().intercepted_filesystem()).unwrap();
    let root = dirs.iter().find(|(_, path)| path == "/").unwrap().0.rep();
    let path = format!("ipfs/{alias}/child");

    assert!(parse_ipfs_path(&path).is_none());
    match store
        .data_mut()
        .intercepted_filesystem()
        .route_open(&Resource::new_borrow(root), &path)
        .unwrap()
    {
        OpenRoute::CidTree(_, relative) => assert_eq!(relative, path),
        OpenRoute::Ipfs(_) | OpenRoute::Wasi { .. } => {
            panic!("slash-bearing CID text must not select a path-form IPFS route")
        }
    }
}

#[tokio::test]
async fn immutable_flags_reject_before_lookup_or_staging() {
    use p3_types::{DescriptorFlags as D, ErrorCode as E, OpenFlags as O};
    let (mut store, root, _) = harness().await;
    let before = std::fs::read_dir(store.data().staging.path())
        .unwrap()
        .count();
    for bits in 1..32 {
        let mut of = O::empty();
        let mut df = D::READ;
        if bits & 1 != 0 {
            df |= D::WRITE;
        }
        if bits & 2 != 0 {
            df |= D::MUTATE_DIRECTORY;
        }
        if bits & 4 != 0 {
            of |= O::CREATE;
        }
        if bits & 8 != 0 {
            of |= O::EXCLUSIVE;
        }
        if bits & 16 != 0 {
            of |= O::TRUNCATE;
        }
        for directory in [false, true] {
            let of = if directory { of | O::DIRECTORY } else { of };
            for path in ["child", "missing", "nested", "unlisted/target"] {
                assert_error(open(&mut store, root, path, of, df).await, E::NotPermitted);
            }
        }
    }
    assert_eq!(
        std::fs::read_dir(store.data().staging.path())
            .unwrap()
            .count(),
        before
    );
    assert_eq!(
        store
            .data()
            .pinner
            .0
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    assert_eq!(
        std::fs::read_dir(store.data().cache.as_ref().unwrap().staging_dir())
            .unwrap()
            .count(),
        0
    );
}

#[tokio::test]
async fn file_base_and_target_types_have_exact_errors() {
    use p3_types::{DescriptorFlags as D, ErrorCode as E, OpenFlags as O};
    let (mut store, root, _) = harness().await;
    for (path, flags, error) in [
        ("child", O::DIRECTORY, E::NotDirectory),
        ("child/", O::empty(), E::NotDirectory),
        ("child/next", O::empty(), E::NotDirectory),
        ("missing", O::empty(), E::NoEntry),
    ] {
        assert_error(open(&mut store, root, path, flags, D::READ).await, error);
    }
    let file_path = store.data().scratch.path().join("base");
    std::fs::write(&file_path, "bytes").unwrap();
    let base = install_read_only(&mut store, &file_path);
    for flags in [O::empty(), O::CREATE] {
        assert_error(
            open(&mut store, base.rep(), "nested", flags, D::WRITE).await,
            E::NotDirectory,
        );
    }
    assert!(read_open(&mut store, root, "nested").await.is_ok());
}

fn assert_error<T: std::fmt::Debug>(
    result: Result<T, p3_types::ErrorCode>,
    expected: p3_types::ErrorCode,
) {
    let actual = result.unwrap_err();
    assert_eq!(
        std::mem::discriminant(&actual),
        std::mem::discriminant(&expected),
        "expected {expected:?}, got {actual:?}"
    );
}

#[derive(Default)]
struct CountingPinner(std::sync::atomic::AtomicUsize);
#[async_trait::async_trait]
impl cache::Pinner for CountingPinner {
    async fn pin(&self, _: &cid::Cid) -> Result<()> {
        Ok(())
    }
    async fn unpin(&self, _: &cid::Cid) -> Result<()> {
        Ok(())
    }
    async fn size(&self, _: &cid::Cid) -> Result<u64> {
        Ok(6)
    }
    async fn fetch(&self, cid: &cid::Cid) -> Result<Vec<u8>> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        anyhow::bail!("unexpected unverified fetch for {cid}")
    }
}
fn read_contents(store: &Store<Harness>, fd: &Fd) -> String {
    use std::io::Read;
    let Descriptor::File(file) = store.data().table.get(fd).unwrap() else {
        panic!("expected file")
    };
    let mut contents = String::new();
    let mut native = &*file.file;
    native.read_to_string(&mut contents).unwrap();
    contents
}
fn write_contents(store: &Store<Harness>, fd: &Fd, contents: &[u8], append: bool) {
    use std::io::{Seek, SeekFrom, Write};
    let Descriptor::File(file) = store.data().table.get(fd).unwrap() else {
        panic!("expected file")
    };
    if append {
        let mut native = &*file.file;
        native.seek(SeekFrom::End(0)).unwrap();
    }
    let mut native = &*file.file;
    native.write_all(contents).unwrap();
}
fn drop_descriptor(store: &mut Store<Harness>, fd: Fd) {
    p3_types::HostDescriptor::drop(&mut store.data_mut().intercepted_filesystem(), fd).unwrap();
}

#[tokio::test]
async fn shared_generation_child_retains_paths_after_parent_drop_and_eviction() {
    const PAYLOAD: &str = "b/nested/payload";
    const SIBLING_PATH: &str = "b/sibling";
    // fetch_path publishes the path bytes. Give one CID room for both files.
    const CID_BYTES: usize = PAYLOAD.len() + SIBLING_PATH.len();

    #[derive(Default)]
    struct Pinner {
        unpinned: Mutex<Vec<Cid>>,
    }
    #[async_trait::async_trait]
    impl cache::Pinner for Pinner {
        async fn pin(&self, _: &cid::Cid) -> Result<()> {
            Ok(())
        }
        async fn unpin(&self, cid: &Cid) -> Result<()> {
            self.unpinned.lock().unwrap().push(*cid);
            Ok(())
        }
        async fn size(&self, _: &cid::Cid) -> Result<u64> {
            Ok(CID_BYTES as u64)
        }
        async fn fetch(&self, _: &cid::Cid) -> Result<Vec<u8>> {
            Ok(b"data".to_vec())
        }
        async fn fetch_path(&self, _: &cid::Cid, path: &str) -> Result<Vec<u8>> {
            Ok(path.as_bytes().to_vec())
        }
    }

    let (mut store, root, _) = harness().await;
    let pinner = Arc::new(Pinner::default());
    let shared = Arc::new(
        cache::PinsetCache::new(
            pinner.clone(),
            CID_BYTES,
            Arc::clone(store.data().resources.host()),
        )
        .await
        .unwrap(),
    );
    store.data_mut().cache = Some(Arc::new(cache::CacheMode::Shared(Arc::clone(&shared))));
    let cid = ipfs::cid_identity::parse_cid(NESTED).unwrap();
    let other = ipfs::cid_identity::parse_cid(DEEPER).unwrap();

    // Materializing leaves creates ancestors that the explicit IPFS route can open.
    for path in [PAYLOAD, SIBLING_PATH] {
        let file = read_open(&mut store, root, &format!("ipfs/{cid}/{path}"))
            .await
            .unwrap();
        drop_descriptor(&mut store, file);
    }
    let (generation, completion) = shared.test_generation(&cid).unwrap();
    let parent = read_open(&mut store, root, &format!("ipfs/{cid}/b"))
        .await
        .unwrap();
    let child = read_open(&mut store, parent.rep(), "nested").await.unwrap();
    drop_descriptor(&mut store, parent);

    // The surviving child came from Wasmtime's relative open, not materialization.
    assert!(pinner.unpinned.lock().unwrap().is_empty());
    shared.ensure(&other).await.unwrap();
    assert_eq!(*pinner.unpinned.lock().unwrap(), [cid]);
    assert_eq!(
        std::fs::read(generation.join("content/subpaths/b/sibling")).unwrap(),
        SIBLING_PATH.as_bytes()
    );
    let file = read_open(&mut store, child.rep(), "payload").await.unwrap();
    drop_descriptor(&mut store, child);
    assert_eq!(read_contents(&store, &file), PAYLOAD);
    assert!(generation.exists());

    // Final-handle release reclaims this generation while the Store/cache stay alive.
    drop_descriptor(&mut store, file);
    tokio::time::timeout(std::time::Duration::from_secs(5), completion.wait())
        .await
        .expect("generation cleanup deadline")
        .unwrap();
    assert!(!generation.exists());
    assert!(shared.test_generation(&cid).is_none());
    assert!(store
        .data()
        .table
        .get(&Resource::<Descriptor>::new_borrow(root))
        .is_ok());
}

async fn create_directory(store: &mut Store<Harness>, base: u32, path: &str) {
    store
        .run_concurrent(async |access| {
            let access = access.with_getter::<IpfsFilesystem>(Harness::intercepted_filesystem);
            <IpfsFilesystem as p3_types::HostDescriptorWithStore<Harness>>::create_directory_at(
                &access,
                Resource::new_borrow(base),
                path.into(),
            )
            .await
        })
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn simultaneous_descriptors_select_distinct_same_name_children() {
    let (mut store, root, _) = harness().await;
    let nested = read_open(&mut store, root, "nested").await.unwrap();
    let sibling = read_open(&mut store, root, "sibling").await.unwrap();
    let deeper = read_open(&mut store, nested.rep(), "deeper").await.unwrap();
    for (base, expected) in [
        (root, "root"),
        (nested.rep(), "nested"),
        (deeper.rep(), "deeper"),
        (sibling.rep(), "sibling"),
        (nested.rep(), "nested"),
    ] {
        let file = read_open(&mut store, base, "child").await.unwrap();
        assert_eq!(read_contents(&store, &file), expected);
    }
}

#[tokio::test]
async fn descriptors_retain_root_snapshot_and_namespace_after_swap() {
    let (mut store, root, _) = harness().await;
    let nested = read_open(&mut store, root, "nested").await.unwrap();
    let sibling = store.data().blocks.sibling;
    store.data().tree.as_ref().unwrap().swap_root(sibling);
    let file = read_open(&mut store, nested.rep(), "child").await.unwrap();
    assert_eq!(read_contents(&store, &file), "nested");
    let file = read_open(&mut store, root, "child").await.unwrap();
    assert_eq!(read_contents(&store, &file), "root");
    let dirs =
        p3_preopens::Host::get_directories(&mut store.data_mut().intercepted_filesystem()).unwrap();
    let new_root = dirs.iter().find(|(_, path)| path == "/").unwrap().0.rep();
    let file = read_open(&mut store, new_root, "child").await.unwrap();
    assert_eq!(read_contents(&store, &file), "sibling");
    let tree = test_tree(
        &store,
        store.data().blocks.deeper,
        store.data().blocks.client.clone(),
        store.data().staging.path().into(),
    );
    store.data_mut().tree = Some(tree);
    let deeper = read_open(&mut store, nested.rep(), "deeper").await.unwrap();
    let file = read_open(&mut store, deeper.rep(), "child").await.unwrap();
    assert_eq!(read_contents(&store, &file), "deeper");
}

#[tokio::test]
async fn drop_and_resource_id_reuse_clear_all_descriptor_context() {
    use p3_types::{DescriptorFlags as D, ErrorCode as E, OpenFlags as O};
    let (mut store, root, tmp) = harness().await;
    let nested = read_open(&mut store, root, "nested").await.unwrap();
    let id = nested.rep();
    drop_descriptor(&mut store, nested);
    assert!(!store.data().descriptors.directories.contains_key(&id));
    // Reuse the slot with a real non-CidTree descriptor. Its child comes from its host directory.
    let path = store.data().scratch.path().to_path_buf();
    std::fs::write(path.join("child"), "replacement").unwrap();
    let replacement = install_read_only(&mut store, &path);
    assert_eq!(
        replacement.rep(),
        id,
        "resource slot must actually be reused"
    );
    let file = read_open(&mut store, id, "child").await.unwrap();
    assert_eq!(read_contents(&store, &file), "replacement");
    drop_descriptor(&mut store, file);
    drop_descriptor(&mut store, replacement);

    // Reuse a /tmp slot for a CidTree directory. Mutation must not delegate to WASI.
    drop_descriptor(&mut store, Resource::new_own(tmp));
    assert!(!store.data().descriptors.writable.contains(&tmp));
    let nested = read_open(&mut store, root, "nested").await.unwrap();
    assert_eq!(nested.rep(), tmp);
    assert_error(
        open(&mut store, nested.rep(), "child", O::CREATE, D::READ).await,
        E::NotPermitted,
    );
    let file = read_open(&mut store, nested.rep(), "child").await.unwrap();
    assert_eq!(read_contents(&store, &file), "nested");

    // Reuse a root routing slot for a file: no root or CidTree metadata survives.
    drop_descriptor(&mut store, Resource::new_own(root));
    assert!(!store.data().descriptors.roots.contains(&root));
    assert!(!store.data().descriptors.directories.contains_key(&root));
    let replacement = install_read_only(&mut store, &path.join("child"));
    assert_eq!(replacement.rep(), root);
    assert_error(
        open(&mut store, root, "nested", O::CREATE, D::WRITE).await,
        E::NotDirectory,
    );
}

#[tokio::test]
async fn nested_paths_stay_in_namespace_and_preserve_literal_spellings() {
    use p3_types::ErrorCode as E;
    let (mut store, root, _) = harness().await;
    let nested = read_open(&mut store, root, "nested").await.unwrap();
    for path in [
        "..",
        "../sibling",
        "a/../../b",
        "/child",
        "//child",
        "/nested/child",
    ] {
        assert_error(read_open(&mut store, nested.rep(), path).await, E::Invalid);
    }
    for path in [
        ".",
        "%2e%2e",
        "%2f",
        "\\",
        &format!("ipfs/{}/child", store.data().blocks.root),
    ] {
        assert_error(read_open(&mut store, nested.rep(), path).await, E::NoEntry);
    }
    let file = read_open(&mut store, nested.rep(), "deeper//child")
        .await
        .unwrap();
    assert_eq!(read_contents(&store, &file), "deeper");
    let same = read_open(&mut store, nested.rep(), "").await.unwrap();
    let file = read_open(&mut store, same.rep(), "child").await.unwrap();
    assert_eq!(read_contents(&store, &file), "nested");
    // A directory returned for the root still cannot select global IPFS routing.
    let reopened_root = read_open(&mut store, root, "").await.unwrap();
    assert_error(
        read_open(
            &mut store,
            reopened_root.rep(),
            &format!("ipfs/{SIBLING}/child"),
        )
        .await,
        E::NoEntry,
    );
}

#[tokio::test]
async fn writable_tmp_delegates_and_does_not_inherit_cidtree_context() {
    use p3_types::{DescriptorFlags as D, OpenFlags as O};
    let (mut store, root, tmp) = harness().await;
    let nested = read_open(&mut store, root, "nested").await.unwrap();
    let reused_id = nested.rep();
    drop_descriptor(&mut store, nested);
    let file = open(&mut store, tmp, "created", O::CREATE, D::READ | D::WRITE)
        .await
        .unwrap();
    assert_eq!(file.rep(), reused_id);
    assert!(!store
        .data()
        .descriptors
        .directories
        .contains_key(&file.rep()));
    assert!(store.data().descriptors.writable.contains(&file.rep()));
    std::fs::write(store.data().scratch.path().join("created"), "scratch-data").unwrap();
    drop_descriptor(&mut store, file);
    let file = open(&mut store, tmp, "created", O::TRUNCATE, D::READ | D::WRITE)
        .await
        .unwrap();
    assert_eq!(read_contents(&store, &file), "");
}

#[tokio::test]
async fn nested_writable_tmp_descriptor_preserves_writable_semantics() {
    use p3_types::{DescriptorFlags as D, OpenFlags as O};
    let (mut store, _, tmp) = harness().await;

    create_directory(&mut store, tmp, "nested").await;
    let nested = open(
        &mut store,
        tmp,
        "nested",
        O::DIRECTORY,
        D::READ | D::MUTATE_DIRECTORY,
    )
    .await
    .unwrap();
    assert!(store.data().descriptors.writable.contains(&nested.rep()));

    let file = open(
        &mut store,
        nested.rep(),
        "probe.txt",
        O::CREATE | O::EXCLUSIVE,
        D::READ | D::WRITE,
    )
    .await
    .unwrap();
    write_contents(&store, &file, b"nested scratch", false);
    write_contents(&store, &file, b" appended", true);
    drop_descriptor(&mut store, file);
    assert_eq!(
        std::fs::read(store.data().scratch.path().join("nested/probe.txt")).unwrap(),
        b"nested scratch appended"
    );

    let file = open(
        &mut store,
        nested.rep(),
        "probe.txt",
        O::TRUNCATE,
        D::READ | D::WRITE,
    )
    .await
    .unwrap();
    assert_eq!(read_contents(&store, &file), "");
    write_contents(&store, &file, b"after truncate", false);
    drop_descriptor(&mut store, file);

    let file = read_open(&mut store, nested.rep(), "probe.txt")
        .await
        .unwrap();
    assert_eq!(read_contents(&store, &file), "after truncate");
}

#[tokio::test]
async fn mutation_on_uncached_root_does_not_request_a_listing() {
    use p3_types::{DescriptorFlags as D, ErrorCode as E, OpenFlags as O};
    let (mut store, _, _) = harness().await;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let staging = tempfile::tempdir().unwrap();
    let tree = test_tree(
        &store,
        store.data().blocks.root,
        ipfs::HttpClient::new(format!("http://{}", listener.local_addr().unwrap())),
        staging.path().into(),
    );
    store.data_mut().tree = Some(tree);
    let dirs =
        p3_preopens::Host::get_directories(&mut store.data_mut().intercepted_filesystem()).unwrap();
    let root = dirs.iter().find(|(_, path)| path == "/").unwrap().0.rep();
    for (of, df) in [
        (O::empty(), D::WRITE),
        (O::empty(), D::MUTATE_DIRECTORY),
        (O::CREATE, D::READ),
        (O::EXCLUSIVE, D::READ),
        (O::TRUNCATE, D::READ),
    ] {
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            open(&mut store, root, "uncached", of, df),
        )
        .await
        .expect("mutation must reject without waiting for IPFS");
        assert_error(result, E::NotPermitted);
    }
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert_eq!(std::fs::read_dir(staging.path()).unwrap().count(), 0);
    assert_eq!(
        store
            .data()
            .pinner
            .0
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

fn replace_tree(store: &mut Store<Harness>, root: Cid, client: ipfs::HttpClient) -> u32 {
    store.data_mut().tree = Some(test_tree(
        store,
        root,
        client,
        store.data().staging.path().into(),
    ));
    p3_preopens::Host::get_directories(&mut store.data_mut().intercepted_filesystem())
        .unwrap()
        .into_iter()
        .find(|(_, path)| path == "/")
        .unwrap()
        .0
        .rep()
}

#[tokio::test]
async fn live_cidtree_read_and_offline_cached_directory_reach_guest_descriptors() {
    let (mut store, root_fd, _) = harness().await;
    let file = read_open(&mut store, root_fd, "nested/child")
        .await
        .unwrap();
    assert_eq!(read_contents(&store, &file), "nested");
    let image = &store.data().blocks;
    let requests = image.requests.lock().unwrap().clone();
    assert_eq!(requests.first(), Some(&image.root));
    assert!(requests.contains(&image.nested));
    assert!(requests.contains(&block_cid(0x55, b"nested")));

    // A fresh tree starts with an empty LRU. The listing must work offline.
    let root = image.root;
    let root_fd = replace_tree(
        &mut store,
        root,
        ipfs::HttpClient::new("http://127.0.0.1:1".into()),
    );
    let fd = read_open(&mut store, root_fd, "nested").await.unwrap();
    let Descriptor::Dir(dir) = store.data().table.get(&fd).unwrap() else {
        panic!("expected directory");
    };
    let opened = cap_std::fs::Dir::from_std_file(dir.dir.try_clone().unwrap());
    let mut names: Vec<_> = opened
        .entries()
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    names.sort();
    assert_eq!(names, ["child", "deeper"]);
}

#[tokio::test]
async fn corrupt_linked_file_chunk_returns_no_guest_descriptor() {
    // UnixFS File with inline "ro" and one linked raw block "ot".
    let (mut store, _, _) = harness().await;
    let chunk = block_cid(0x55, b"ot");
    let file_block = ipld_dagpb::PbNode {
        links: vec![ipld_dagpb::PbLink {
            cid: chunk,
            name: None,
            size: Some(2),
        }],
        data: Some(bytes::Bytes::from_static(&[
            8, 2, 18, 2, b'r', b'o', 24, 4, 32, 2,
        ])),
    }
    .into_bytes();
    let file = block_cid(0x70, &file_block);
    let (root, root_bytes) = directory(&[("chunked", file, file_block.len() as u64 + 2)]);
    let image = &store.data().blocks;
    image.blocks.lock().unwrap().extend([
        (root, root_bytes),
        (file, file_block),
        (chunk, b"ot".to_vec()),
    ]);
    let client = image.client.clone();
    let root_fd = replace_tree(&mut store, root, client);
    let fd = read_open(&mut store, root_fd, "chunked").await.unwrap();
    assert_eq!(read_contents(&store, &fd), "root");
    drop_descriptor(&mut store, fd);
    store
        .data()
        .blocks
        .blocks
        .lock()
        .unwrap()
        .insert(chunk, b"xx".to_vec());
    assert_error(
        read_open(&mut store, root_fd, "chunked").await,
        p3_types::ErrorCode::Io,
    );
}

#[tokio::test]
async fn corrupt_cached_directory_cannot_redirect_guest_open() {
    let (mut store, _, _) = harness().await;
    let image = &store.data().blocks;
    let root = image.root;
    let replacement = image.blocks.lock().unwrap()[&image.sibling].clone();
    std::fs::write(
        store
            .data()
            .staging
            .path()
            .join(format!("{root}.unixfs-block")),
        replacement,
    )
    .unwrap();
    let client = image.client.clone();
    let root_fd = replace_tree(&mut store, root, client);
    assert_error(
        read_open(&mut store, root_fd, "child").await,
        p3_types::ErrorCode::Io,
    );
}

#[tokio::test]
async fn cidtree_rejects_overlong_guest_traversal_before_lookup() {
    let (mut store, root_fd, _) = harness().await;
    let path = vec!["nested"; 129].join("/");
    assert!(read_open(&mut store, root_fd, &path).await.is_err());
    assert!(store.data().blocks.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn stale_directory_stub_cannot_publish_extra_guest_entries() {
    let (mut store, root_fd, _) = harness().await;
    let nested = store.data().blocks.nested;
    let stub = store.data().staging.path().join(format!("dir-{nested}"));
    std::fs::create_dir(&stub).unwrap();
    std::fs::write(stub.join("forged"), b"").unwrap();
    assert_error(
        read_open(&mut store, root_fd, "nested").await,
        p3_types::ErrorCode::Io,
    );
}

async fn read_directory_entries(
    store: &mut Store<Harness>,
    root: u32,
) -> Vec<(String, p3_types::DescriptorType)> {
    try_read_directory_entries(store, root).await.unwrap()
}

async fn try_read_directory_entries(
    store: &mut Store<Harness>,
    root: u32,
) -> Result<Vec<(String, p3_types::DescriptorType)>, p3_types::ErrorCode> {
    use std::{
        pin::Pin,
        task::{Context, Poll},
    };
    use wasmtime::component::{Source, StreamConsumer, StreamResult};
    use wasmtime::{AsContextMut, StoreContextMut};

    struct Entries(tokio::sync::mpsc::UnboundedSender<p3_types::DirectoryEntry>);
    impl StreamConsumer<Harness> for Entries {
        type Item = p3_types::DirectoryEntry;
        fn poll_consume(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            mut store: StoreContextMut<'_, Harness>,
            mut source: Source<'_, Self::Item>,
            _: bool,
        ) -> Poll<wasmtime::Result<StreamResult>> {
            let mut entries = Vec::with_capacity(source.remaining(&mut store));
            source.read(store, &mut entries)?;
            for entry in entries {
                self.0.send(entry).unwrap();
            }
            Poll::Ready(Ok(StreamResult::Completed))
        }
    }

    struct Status(tokio::sync::mpsc::UnboundedSender<Result<(), p3_types::ErrorCode>>);
    impl wasmtime::component::FutureConsumer<Harness> for Status {
        type Item = Result<(), p3_types::ErrorCode>;
        fn poll_consume(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            store: StoreContextMut<'_, Harness>,
            mut source: Source<'_, Self::Item>,
            _: bool,
        ) -> Poll<wasmtime::Result<()>> {
            let mut value = None;
            source.read(store, &mut value)?;
            self.0.send(value.unwrap()).unwrap();
            Poll::Ready(Ok(()))
        }
    }

    let mut entries = store
        .run_concurrent(async |access| {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let (done, mut status_rx) = tokio::sync::mpsc::unbounded_channel();
            access.with(|mut store| {
                let view = Access::<Harness, IpfsFilesystem>::new(
                    store.as_context_mut(),
                    Harness::intercepted_filesystem,
                );
                let (entries, status) = <IpfsFilesystem as p3_types::HostDescriptorWithStore<
                    Harness,
                >>::read_directory(
                    view, Resource::new_borrow(root)
                )
                .unwrap();
                entries.pipe(&mut store, Entries(tx)).unwrap();
                status.pipe(&mut store, Status(done)).unwrap();
            });
            let mut entries = Vec::new();
            while let Some(entry) = rx.recv().await {
                entries.push((entry.name, entry.type_));
            }
            status_rx.recv().await.unwrap().map(|()| entries)
        })
        .await
        .unwrap()?;
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(entries)
}

#[tokio::test]
async fn root_preopen_readdir_streams_verified_names_and_types() {
    let (mut store, root, _) = harness().await;
    std::fs::write(store.data().staging.path().join("private"), b"").unwrap();
    let entries = read_directory_entries(&mut store, root).await;
    use p3_types::DescriptorType::{Directory, RegularFile};
    assert!(
        matches!(entries.as_slice(), [(a, RegularFile), (b, Directory), (c, Directory)] if a == "child" && b == "nested" && c == "sibling")
    );
}

#[tokio::test]
async fn raw_file_length_must_match_parent_link_before_guest_open() {
    let (mut store, _, _) = harness().await;
    let file = block_cid(0x55, b"nested");
    let (root, bytes) = directory(&[("short", file, 1)]);
    let image = &store.data().blocks;
    image.blocks.lock().unwrap().insert(root, bytes);
    let client = image.client.clone();
    let root_fd = replace_tree(&mut store, root, client);
    assert_error(
        read_open(&mut store, root_fd, "short").await,
        p3_types::ErrorCode::Io,
    );
}

#[tokio::test]
async fn directory_link_limit_applies_before_child_block_reads() {
    let (mut store, _, _) = harness().await;
    let image = &store.data().blocks;
    let names = (0..4097).map(|i| format!("dir-{i}")).collect::<Vec<_>>();
    let links = names
        .iter()
        .map(|name| (name.as_str(), image.nested, 1))
        .collect::<Vec<_>>();
    let (root, block) = directory(&links);
    image.blocks.lock().unwrap().insert(root, block);
    let client = image.client.clone();
    let root_fd = replace_tree(&mut store, root, client);
    assert_error(
        read_open(&mut store, root_fd, "dir-0").await,
        p3_types::ErrorCode::Io,
    );
    assert_eq!(*store.data().blocks.requests.lock().unwrap(), [root]);
}

#[tokio::test]
async fn oversized_kubo_file_releases_staging_and_guest_can_retry() {
    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpListener;

    let (mut store, root, _) = harness_with_limits(cache::CellLimits::new(1).unwrap()).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = ipfs::HttpClient::new(format!("http://{}", listener.local_addr().unwrap()));
    let shared = Arc::new(
        cache::PinsetCache::new(
            Arc::new(client),
            1024,
            Arc::clone(store.data().resources.host()),
        )
        .await
        .unwrap(),
    );
    store.data_mut().cache = Some(Arc::new(cache::CacheMode::Shared(Arc::clone(&shared))));
    let cid = block_cid(0x55, b"payload");
    let path = format!("ipfs/{cid}");
    let cat = format!("cat?arg=/ipfs/{cid}");
    let server = tokio::spawn(async move {
        // Keep the oversized response open until the retry. A body EOF cannot
        // cause the rejection, and the second open must issue a fresh request.
        let mut held = None;
        let oversized = u64::MAX / 2;
        let listing = r#"{"Objects":[{"Links":[]}]}"#;
        for (request, length, body) in [
            (
                format!("ls?arg=%2Fipfs%2F{cid}"),
                listing.len() as u64,
                listing,
            ),
            (format!("pin/add?arg={cid}"), 0, ""),
            (cat.clone(), oversized, "p"),
            (cat, 7, "payload"),
        ] {
            let (mut socket, line) = receive_request(&listener).await;
            assert_eq!(line, format!("POST /api/v0/{request} HTTP/1.1\r\n"));
            let response = format!(
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {length}\r\n\r\n{body}"
            );
            socket.write_all(response.as_bytes()).await.unwrap();
            if length == oversized {
                held = Some(socket);
            }
        }
        drop(held);
    });

    let rejected = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        read_open(&mut store, root, &path),
    )
    .await
    .expect("oversized response must fail before the body completes");
    assert_error(rejected, p3_types::ErrorCode::Io);
    assert!(store.data().resources.try_logical_io().is_ok());
    let (generation, _) = shared.test_generation(&cid).unwrap();
    assert_eq!(
        std::fs::read_dir(generation.join("parts")).unwrap().count(),
        0
    );
    assert!(!generation.join("content/root").exists());

    let file = read_open(&mut store, root, &path).await.unwrap();
    assert_eq!(read_contents(&store, &file), "payload");
    server.await.unwrap();
}

struct VerifiedPinner {
    client: ipfs::HttpClient,
}

#[async_trait::async_trait]
impl cache::Pinner for VerifiedPinner {
    async fn pin(&self, _: &Cid) -> Result<()> {
        Ok(())
    }
    async fn unpin(&self, _: &Cid) -> Result<()> {
        Ok(())
    }
    async fn fetch(&self, cid: &Cid) -> Result<Vec<u8>> {
        crate::image::read_verified_path(&self.client, *cid, "").await
    }
    async fn fetch_path(&self, cid: &Cid, path: &str) -> Result<Vec<u8>> {
        crate::image::read_verified_path(&self.client, *cid, path).await
    }
    async fn list_directory(
        &self,
        cid: &Cid,
        path: &str,
    ) -> Result<Option<Vec<cache::DirectoryEntry>>> {
        crate::image::read_verified_directory(&self.client, *cid, path).await
    }
    async fn size(&self, _: &Cid) -> Result<u64> {
        Ok(1 << 20)
    }
}

async fn install_shared_pinner(
    store: &mut Store<Harness>,
    pinner: Arc<dyn cache::Pinner>,
) -> Arc<cache::PinsetCache> {
    let shared = Arc::new(
        cache::PinsetCache::new(pinner, 1 << 20, Arc::clone(store.data().resources.host()))
            .await
            .unwrap(),
    );
    store.data_mut().cache = Some(Arc::new(cache::CacheMode::Shared(Arc::clone(&shared))));
    shared
}

#[tokio::test]
async fn shared_route_preserves_verified_missing_edge_as_no_entry() {
    let (mut store, root, _) = harness().await;
    let client = store.data().blocks.client.clone();
    let nested = store.data().blocks.nested;
    install_shared_pinner(&mut store, Arc::new(VerifiedPinner { client })).await;

    assert_error(
        read_open(&mut store, root, &format!("ipfs/{nested}/Byte.glia")).await,
        p3_types::ErrorCode::NoEntry,
    );
    let file = read_open(&mut store, root, &format!("ipfs/{nested}/child"))
        .await
        .unwrap();
    assert_eq!(read_contents(&store, &file), "nested");
}

#[tokio::test]
async fn shared_route_preserves_whiteout_removed_edge_as_no_entry() {
    let (mut store, root, _) = harness().await;
    let client = store.data().blocks.client.clone();
    let byte_file = block_cid(0x55, b"byte");
    let other_file = block_cid(0x55, b"other");
    let (base, base_block) =
        directory(&[("Byte.glia", byte_file, 4), ("Other.glia", other_file, 5)]);
    {
        let mut blocks = store.data().blocks.blocks.lock().unwrap();
        blocks.insert(byte_file, b"byte".to_vec());
        blocks.insert(other_file, b"other".to_vec());
        blocks.insert(base, base_block);
    }
    let (whiteout, whiteout_block) =
        crate::image::encode_whiteout_layer(None, &["/Byte.glia"]).unwrap();
    store
        .data()
        .blocks
        .blocks
        .lock()
        .unwrap()
        .insert(whiteout, whiteout_block);
    let (effective, composed) =
        crate::image::compose_whiteout_blocks_for_test(&[base, whiteout], &client)
            .await
            .unwrap();
    {
        let mut blocks = store.data().blocks.blocks.lock().unwrap();
        for (cid, bytes) in composed {
            blocks.insert(cid, bytes);
        }
    }
    install_shared_pinner(&mut store, Arc::new(VerifiedPinner { client })).await;

    assert_error(
        read_open(&mut store, root, &format!("ipfs/{effective}/Byte.glia")).await,
        p3_types::ErrorCode::NoEntry,
    );
    let file = read_open(&mut store, root, &format!("ipfs/{effective}/Other.glia"))
        .await
        .unwrap();
    assert_eq!(read_contents(&store, &file), "other");
    let directory = open(
        &mut store,
        root,
        &format!("ipfs/{effective}"),
        p3_types::OpenFlags::DIRECTORY,
        p3_types::DescriptorFlags::READ,
    )
    .await
    .unwrap();
    let entries = read_directory_entries(&mut store, directory.rep()).await;
    use p3_types::DescriptorType::RegularFile;
    assert!(
        matches!(entries.as_slice(), [(name, RegularFile)] if name == "Other.glia"),
        "{entries:?}"
    );
}

enum FetchFailure {
    Unavailable,
    Malformed,
    Cancelled,
}

struct FailingPinner(FetchFailure);

#[async_trait::async_trait]
impl cache::Pinner for FailingPinner {
    async fn pin(&self, _: &Cid) -> Result<()> {
        Ok(())
    }
    async fn unpin(&self, _: &Cid) -> Result<()> {
        Ok(())
    }
    async fn fetch(&self, _: &Cid) -> Result<Vec<u8>> {
        Err(self.failure())
    }
    async fn fetch_path(&self, _: &Cid, _: &str) -> Result<Vec<u8>> {
        Err(self.failure())
    }
    async fn list_directory(&self, _: &Cid, _: &str) -> Result<Option<Vec<cache::DirectoryEntry>>> {
        Err(self.failure())
    }
    async fn size(&self, _: &Cid) -> Result<u64> {
        Ok(1 << 20)
    }
}

impl FailingPinner {
    fn failure(&self) -> anyhow::Error {
        match self.0 {
            FetchFailure::Unavailable => anyhow::anyhow!("block was not found locally"),
            FetchFailure::Malformed => anyhow::Error::new(
                crate::image::CompositionError::InvalidDag("malformed UnixFS data".into()),
            ),
            FetchFailure::Cancelled => {
                std::io::Error::new(std::io::ErrorKind::Interrupted, "filesystem root closed")
                    .into()
            }
        }
    }
}

#[tokio::test]
async fn shared_route_keeps_unavailable_malformed_and_cancelled_reads_distinct() {
    for (failure, expected) in [
        (FetchFailure::Unavailable, p3_types::ErrorCode::Io),
        (FetchFailure::Malformed, p3_types::ErrorCode::Io),
        (FetchFailure::Cancelled, p3_types::ErrorCode::Interrupted),
    ] {
        let (mut store, root, _) = harness().await;
        install_shared_pinner(&mut store, Arc::new(FailingPinner(failure))).await;
        let cid = block_cid(0x55, b"failed fetch");
        assert_error(
            read_open(&mut store, root, &format!("ipfs/{cid}/Byte.glia")).await,
            expected,
        );
    }

    let (mut store, root, _) = harness().await;
    let client = store.data().blocks.client.clone();
    let malformed = block_cid(0x55, b"not a directory");
    store
        .data()
        .blocks
        .blocks
        .lock()
        .unwrap()
        .insert(malformed, b"not a directory".to_vec());
    install_shared_pinner(&mut store, Arc::new(VerifiedPinner { client })).await;
    assert_error(
        read_open(&mut store, root, &format!("ipfs/{malformed}/Byte.glia")).await,
        p3_types::ErrorCode::Io,
    );
}

#[tokio::test]
async fn ordinary_directory_errors_keep_existing_classification() {
    for (failure, expected) in [
        (FetchFailure::Unavailable, p3_types::ErrorCode::Io),
        (FetchFailure::Malformed, p3_types::ErrorCode::Io),
        (FetchFailure::Cancelled, p3_types::ErrorCode::Interrupted),
    ] {
        let (mut store, root, _) = harness().await;
        install_shared_pinner(&mut store, Arc::new(FailingPinner(failure))).await;
        let cid = block_cid(0x70, b"directory block");
        assert_error(
            open(
                &mut store,
                root,
                &format!("ipfs/{cid}"),
                p3_types::OpenFlags::DIRECTORY,
                p3_types::DescriptorFlags::READ,
            )
            .await,
            expected,
        );
    }

    let (mut store, root, _) = harness().await;
    let client = store.data().blocks.client.clone();
    let nested = store.data().blocks.nested;
    install_shared_pinner(&mut store, Arc::new(VerifiedPinner { client })).await;
    assert_error(
        open(
            &mut store,
            root,
            &format!("ipfs/{nested}/Missing"),
            p3_types::OpenFlags::DIRECTORY,
            p3_types::DescriptorFlags::READ,
        )
        .await,
        p3_types::ErrorCode::NoEntry,
    );
}

async fn hash_path(
    store: &mut Store<Harness>,
    base: u32,
    path: &str,
) -> Result<p3_types::MetadataHashValue, p3_types::ErrorCode> {
    store
        .run_concurrent(async |access| {
            let access = access.with_getter::<IpfsFilesystem>(Harness::intercepted_filesystem);
            <IpfsFilesystem as p3_types::HostDescriptorWithStore<Harness>>::metadata_hash_at(
                &access,
                Resource::new_borrow(base),
                p3_types::PathFlags::empty(),
                path.into(),
            )
            .await
            .map_err(|error| error.downcast().expect("filesystem error"))
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn cached_ipfs_directory_reads_require_logical_io_and_allow_retry() {
    let (mut store, root, _) = harness_with_limits(cache::CellLimits::new(1).unwrap()).await;
    let client = store.data().blocks.client.clone();
    let cid = store.data().blocks.nested;
    install_shared_pinner(&mut store, Arc::new(VerifiedPinner { client })).await;
    let directory = open(
        &mut store,
        root,
        &format!("ipfs/{cid}"),
        p3_types::OpenFlags::DIRECTORY,
        p3_types::DescriptorFlags::READ,
    )
    .await
    .unwrap();
    assert!(store
        .data()
        .descriptors
        .ipfs_directories
        .contains_key(&directory.rep()));
    let held = store.data().resources.try_logical_io().unwrap();
    assert!(matches!(
        try_read_directory_entries(&mut store, directory.rep()).await,
        Err(p3_types::ErrorCode::Busy)
    ));
    drop(held);
    assert!(!read_directory_entries(&mut store, directory.rep())
        .await
        .is_empty());
}

#[tokio::test]
async fn shared_route_enumerates_ordinary_ipfs_directory_entries() {
    let (mut store, root, _) = harness().await;
    let client = store.data().blocks.client.clone();
    let byte_text = b"let value = 1\n";
    let other_text = b"let value = 2\n";
    let byte_file = block_cid(0x55, byte_text);
    let other_file = block_cid(0x55, other_text);
    let (base, base_block) = directory(&[
        ("Byte.glia", byte_file, byte_text.len() as u64),
        ("Other.glia", other_file, other_text.len() as u64),
    ]);
    {
        let mut blocks = store.data().blocks.blocks.lock().unwrap();
        blocks.insert(byte_file, byte_text.to_vec());
        blocks.insert(other_file, other_text.to_vec());
        blocks.insert(base, base_block);
    }
    install_shared_pinner(&mut store, Arc::new(VerifiedPinner { client })).await;

    let file = read_open(&mut store, root, &format!("ipfs/{base}/Byte.glia"))
        .await
        .unwrap();
    assert_eq!(read_contents(&store, &file), "let value = 1\n");

    let opened_directory = open(
        &mut store,
        root,
        &format!("ipfs/{base}"),
        p3_types::OpenFlags::DIRECTORY,
        p3_types::DescriptorFlags::READ,
    )
    .await
    .unwrap();
    assert!(matches!(
        get_type(&mut store, opened_directory.rep()).await.unwrap(),
        p3_types::DescriptorType::Directory
    ));
    let entries = read_directory_entries(&mut store, opened_directory.rep()).await;
    use p3_types::DescriptorType::RegularFile;
    assert!(
        matches!(entries.as_slice(), [(a, RegularFile), (b, RegularFile)] if a == "Byte.glia" && b == "Other.glia"),
        "{entries:?}"
    );
    let relative = read_open(&mut store, opened_directory.rep(), "Byte.glia")
        .await
        .unwrap();
    assert_eq!(read_contents(&store, &relative), "let value = 1\n");
    hash_path(&mut store, opened_directory.rep(), "Byte.glia")
        .await
        .unwrap();
    assert!(matches!(
        hash_path(&mut store, opened_directory.rep(), "missing").await,
        Err(p3_types::ErrorCode::NoEntry)
    ));
    assert_error(
        open(
            &mut store,
            opened_directory.rep(),
            "new.glia",
            p3_types::OpenFlags::CREATE,
            p3_types::DescriptorFlags::READ | p3_types::DescriptorFlags::WRITE,
        )
        .await,
        p3_types::ErrorCode::NotPermitted,
    );
    assert_error(
        open(
            &mut store,
            root,
            &format!("ipfs/{byte_file}"),
            p3_types::OpenFlags::DIRECTORY,
            p3_types::DescriptorFlags::READ,
        )
        .await,
        p3_types::ErrorCode::NotDirectory,
    );

    let (empty, empty_block) = directory(&[]);
    store
        .data()
        .blocks
        .blocks
        .lock()
        .unwrap()
        .insert(empty, empty_block);
    let empty_directory = open(
        &mut store,
        root,
        &format!("ipfs/{empty}"),
        p3_types::OpenFlags::DIRECTORY,
        p3_types::DescriptorFlags::READ,
    )
    .await
    .unwrap();
    assert!(read_directory_entries(&mut store, empty_directory.rep())
        .await
        .is_empty());

    store.data_mut().cache = None;
    assert_error(
        open(
            &mut store,
            root,
            &format!("ipfs/{empty}"),
            p3_types::OpenFlags::DIRECTORY,
            p3_types::DescriptorFlags::READ,
        )
        .await,
        p3_types::ErrorCode::NoEntry,
    );
}

#[tokio::test]
async fn ordinary_ipfs_directory_listing_preserves_unixfs_entry_types() {
    let (mut store, root, _) = harness().await;
    let client = store.data().blocks.client.clone();
    let raw_text = b"raw";
    let unix_text = b"let value = 1\n";
    let raw = block_cid(0x55, raw_text);
    let mut file_data = vec![8, 2, 0x12, unix_text.len() as u8];
    file_data.extend_from_slice(unix_text);
    file_data.extend_from_slice(&[0x18, unix_text.len() as u8]);
    let file_block = ipld_dagpb::PbNode {
        links: vec![],
        data: Some(bytes::Bytes::from(file_data)),
    }
    .into_bytes();
    let file = block_cid(0x70, &file_block);
    let symlink_block = ipld_dagpb::PbNode {
        links: vec![],
        data: Some(bytes::Bytes::from_static(&[8, 4, 0x12, 1, b'x'])),
    }
    .into_bytes();
    let symlink = block_cid(0x70, &symlink_block);
    let (folder, folder_block) = directory(&[]);
    let (base, base_block) = directory(&[
        ("Alpha.glia", raw, raw_text.len() as u64),
        ("Beta.glia", file, file_block.len() as u64),
        ("Folder.glia", folder, folder_block.len() as u64),
        ("Link.glia", symlink, symlink_block.len() as u64),
    ]);
    {
        let mut blocks = store.data().blocks.blocks.lock().unwrap();
        blocks.insert(raw, raw_text.to_vec());
        blocks.insert(file, file_block);
        blocks.insert(symlink, symlink_block);
        blocks.insert(folder, folder_block);
        blocks.insert(base, base_block);
    }
    install_shared_pinner(&mut store, Arc::new(VerifiedPinner { client })).await;
    let opened_directory = open(
        &mut store,
        root,
        &format!("ipfs/{base}"),
        p3_types::OpenFlags::DIRECTORY,
        p3_types::DescriptorFlags::READ,
    )
    .await
    .unwrap();
    let entries = read_directory_entries(&mut store, opened_directory.rep()).await;
    use p3_types::DescriptorType::{Directory, RegularFile, SymbolicLink};
    assert!(
        matches!(
            entries.as_slice(),
            [(a, RegularFile), (b, RegularFile), (c, Directory), (d, SymbolicLink)]
                if a == "Alpha.glia"
                    && b == "Beta.glia"
                    && c == "Folder.glia"
                    && d == "Link.glia"
        ),
        "{entries:?}"
    );
    let nested = read_open(&mut store, opened_directory.rep(), "Folder.glia/")
        .await
        .unwrap();
    assert!(read_directory_entries(&mut store, nested.rep())
        .await
        .is_empty());
    assert_error(
        read_open(&mut store, nested.rep(), "../Alpha.glia").await,
        p3_types::ErrorCode::Invalid,
    );
    let file = read_open(&mut store, opened_directory.rep(), "Beta.glia")
        .await
        .unwrap();
    assert_eq!(read_contents(&store, &file), "let value = 1\n");
}

#[tokio::test]
async fn ordinary_directory_rejects_unsupported_raw_cids() {
    let (store, _, _) = harness().await;
    let image = &store.data().blocks;
    let raw = Cid::new_v1(0x55, cid::multihash::Multihash::wrap(0, b"x").unwrap());
    let (parent, block) = directory(&[("x", raw, 1)]);
    image.blocks.lock().unwrap().insert(parent, block);
    for cid in [raw, parent] {
        let error = crate::image::read_verified_directory(&image.client, cid, "")
            .await
            .unwrap_err();
        assert!(matches!(
            error.downcast_ref::<crate::image::CompositionError>(),
            Some(crate::image::CompositionError::UnsupportedProfile(_))
        ));
    }
}
