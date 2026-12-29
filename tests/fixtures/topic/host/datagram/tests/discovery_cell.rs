//! Controlled P3 qualification of the production discovery Cell.
//!
//! Uses the production InterfaceView, ConnectivityView, DatagramTopic and
//! native CandidateSink servers. The Cell runs from its compiled WASI
//! component and sources timing and origin randomness from WASI at runtime.
use super::*;
use crate::{check_discovery, check_exit, process, production::launch};
use authority::discovery_capnp::{connectivity, interfaces, Transport};
use authority::discovery_types::encode_listen_suffix;
use std::net::SocketAddrV4;
use std::time::Duration;
use tokio::sync::watch;
use topic_probe::survey_v1_wire::{self, Advertisement, Packet as WirePacket};
use ww::rpc::discovery::ConnectivityView;
use ww::rpc::topic::datagram::InterfaceView;

fn tcp(port: u16) -> Vec<u8> {
    encode_listen_suffix(Transport::Tcp, port).unwrap()
}

fn quic(port: u16) -> Vec<u8> {
    encode_listen_suffix(Transport::QuicV1, port).unwrap()
}

fn wire_packet(
    request: bool,
    origin: u32,
    advertisement: Option<(u8, Vec<Vec<u8>>)>,
) -> capnp::Result<Vec<u8>> {
    let advertisement = advertisement.map(|(byte, transports)| Advertisement {
        peer_id: peer(byte).to_bytes(),
        transports,
    });
    survey_v1_wire::encode(&WirePacket {
        request,
        distance: 32,
        origin,
        advertisement,
    })
    .map_err(|error| capnp::Error::failed(format!("wire encode: {error:?}")))
}

async fn observe(host: &Host, source: SocketAddrV4, bytes: &[u8]) -> capnp::Result<()> {
    host.observe(Packet {
        generation: &host.scope.interface,
        ingress: Some(host.scope.interface.index),
        destination: Some(GROUP),
        source: Some(source),
        truncated: false,
        data: bytes,
    })
    .await
}

async fn recv_packet(host: &Host) -> capnp::Result<WirePacket> {
    let (destination, bytes) = tokio::time::timeout(Duration::from_secs(2), host.scope.port.recv())
        .await
        .expect("timed out waiting for discovery publication")?;
    assert_eq!(destination, GROUP);
    survey_v1_wire::decode(&bytes)
        .map_err(|error| capnp::Error::failed(format!("wire decode: {error:?}")))
}

async fn wait_records(recorder: &Rc<Recorder>, expected: usize) -> capnp::Result<()> {
    for _ in 0..400 {
        if recorder.records.borrow().len() >= expected {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    Err(capnp::Error::failed(format!(
        "timed out waiting for {expected} nominations"
    )))
}

fn assert_advertisement(packet: &WirePacket, suffixes: &[Vec<u8>]) {
    let advertisement = packet
        .advertisement
        .as_ref()
        .expect("expected an advertisement");
    assert_eq!(advertisement.peer_id, b"topic-probe");
    assert_eq!(advertisement.transports, suffixes);
}

struct Caps {
    epochs: watch::Sender<Epoch>,
    epoch: EpochGuard,
    view: Rc<InterfaceView>,
    connectivity: Rc<ConnectivityView>,
}

fn caps() -> Caps {
    let (epochs, receiver) = watch::channel(Epoch::zero());
    let epoch = EpochGuard {
        issued_seq: 0,
        receiver,
    };
    let view = InterfaceView::new(epoch.clone(), 2.try_into().unwrap());
    let connectivity = ConnectivityView::new(epoch.clone());
    Caps {
        epochs,
        epoch,
        view,
        connectivity,
    }
}

async fn launch_cell(executor: &executor::Client, caps: &Caps) -> capnp::Result<process::Client> {
    launch(
        executor,
        &caps.epoch,
        "discovery",
        [
            ("discovery.interfaces", caps.view.client().client),
            ("discovery.connectivity", caps.connectivity.client().client),
        ],
    )
    .await
}

#[tokio::test(flavor = "current_thread")]
async fn production_cell_active_startup_retries_and_epoch_retirement() {
    check_discovery(async |executor| {
        let caps = caps();
        let host = Host::new(caps.epoch.clone(), recorder())?;
        let suffixes = vec![tcp(43144), quic(43145)];
        caps.view
            .publish(None, host.topic(), host.native_sink(), &suffixes)?;
        let process = launch_cell(&executor, &caps).await?;

        let first = recv_packet(&host).await?;
        assert!(first.request);
        assert_eq!(first.distance, 32);
        assert_advertisement(&first, &suffixes);
        let origin = first.origin;

        // The active retry is scheduled by the production WASI clock and keeps
        // the same independently random origin.
        let second = recv_packet(&host).await?;
        assert!(second.request);
        assert_eq!(second.origin, origin);
        assert_advertisement(&second, &suffixes);

        // Compatible authenticated contact stops fast retries.
        assert!(caps.connectivity.set(true)?);
        tokio::time::sleep(Duration::from_millis(350)).await;
        assert!(host.scope.port.try_recv()?.is_none());

        // Epoch retirement cancels the subscription and ends the Cell cleanly.
        caps.epochs.send_modify(|epoch| epoch.seq += 1);
        check_exit("production discovery", &process).await?;
        assert!(!caps.view.has_waiter());
        assert!(!caps.connectivity.has_waiter());
        host.retire().await;
        Ok(())
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn production_cell_passive_advertisement_nominates_tcp_and_quic() {
    check_discovery(async |executor| {
        let caps = caps();
        assert!(caps.connectivity.set(true)?);
        let recorder = recorder();
        let host = Host::new(caps.epoch.clone(), recorder.clone())?;
        let suffixes = vec![tcp(43144), quic(43145)];
        caps.view
            .publish(None, host.topic(), host.native_sink(), &suffixes)?;
        let process = launch_cell(&executor, &caps).await?;

        let startup = recv_packet(&host).await?;
        assert!(!startup.request);
        assert_advertisement(&startup, &suffixes);

        let advertisement =
            wire_packet(false, 0x0102_0304, Some((1, vec![tcp(43144), quic(43145)])))?;
        observe(&host, SOURCE, &advertisement).await?;
        wait_records(&recorder, 2).await?;
        {
            let records = recorder.records.borrow();
            assert_eq!(records.len(), 2);
            for (index, (transport, port)) in [(Transport::Tcp, 43144), (Transport::QuicV1, 43145)]
                .into_iter()
                .enumerate()
            {
                let record = &records[index];
                assert_eq!(record.peer, peer(1));
                assert_eq!(record.transport, transport);
                assert_eq!(record.address, SocketAddrV4::new(*SOURCE.ip(), port));
                assert!(Rc::ptr_eq(&record.interface, &host.scope.interface));
            }
        }

        // A request from another origin produces one bounded-delay
        // advertisement with the Cell's stable origin.
        let request_origin = startup.origin.wrapping_add(0x8000_0000);
        let request = wire_packet(true, request_origin, None)?;
        observe(&host, SOURCE, &request).await?;
        let reply = recv_packet(&host).await?;
        assert!(!reply.request);
        assert_eq!(reply.origin, startup.origin);
        assert_advertisement(&reply, &suffixes);

        caps.epochs.send_modify(|epoch| epoch.seq += 1);
        check_exit("production discovery", &process).await?;
        host.retire().await;
        Ok(())
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn production_cell_listener_updates_and_withdrawal() {
    check_discovery(async |executor| {
        let caps = caps();
        assert!(caps.connectivity.set(true)?);
        let host = Host::new(caps.epoch.clone(), recorder())?;
        let initial = vec![tcp(43144)];
        let generation = caps
            .view
            .publish(None, host.topic(), host.native_sink(), &initial)?;
        let process = launch_cell(&executor, &caps).await?;

        let startup = recv_packet(&host).await?;
        assert!(!startup.request);
        assert_advertisement(&startup, &initial);

        let updated = vec![quic(43145)];
        assert!(caps.view.update_listeners(generation, &updated)? > 0);
        tokio::time::sleep(Duration::from_millis(200)).await;
        let request_origin = startup.origin.wrapping_add(1);
        observe(&host, SOURCE, &wire_packet(true, request_origin, None)?).await?;
        let reply = recv_packet(&host).await?;
        assert_advertisement(&reply, &updated);

        // With no eligible listeners the Cell remains request-only and silent.
        assert!(caps.view.update_listeners(generation, &[])? > 0);
        tokio::time::sleep(Duration::from_millis(200)).await;
        observe(
            &host,
            SOURCE,
            &wire_packet(true, request_origin.wrapping_add(1), None)?,
        )
        .await?;
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(host.scope.port.try_recv()?.is_none());

        caps.epochs.send_modify(|epoch| epoch.seq += 1);
        check_exit("production discovery", &process).await?;
        host.retire().await;
        Ok(())
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn production_cell_recovers_after_publish_overload() {
    check_discovery(async |executor| {
        let caps = caps();
        assert!(caps.connectivity.set(true)?);
        let host = Host::new(caps.epoch.clone(), recorder())?;
        let suffixes = vec![tcp(43144)];
        caps.view
            .publish(None, host.topic(), host.native_sink(), &suffixes)?;
        let process = launch_cell(&executor, &caps).await?;

        let startup = recv_packet(&host).await?;
        let origin = startup.origin;

        // Two replies fill the two Host egress slots without draining.
        observe(&host, SOURCE, &wire_packet(true, origin ^ 1, None)?).await?;
        tokio::time::sleep(Duration::from_millis(200)).await;
        observe(&host, SOURCE, &wire_packet(true, origin ^ 2, None)?).await?;
        tokio::time::sleep(Duration::from_millis(200)).await;

        // A third reply is rejected immediately as Overloaded. The Cell drops
        // the work, warns, and leaves the two admitted publications intact.
        observe(&host, SOURCE, &wire_packet(true, origin ^ 3, None)?).await?;
        tokio::time::sleep(Duration::from_millis(200)).await;

        let first = host.scope.port.try_recv()?.expect("first egress missing");
        let second = host.scope.port.try_recv()?.expect("second egress missing");
        assert!(host.scope.port.try_recv()?.is_none());
        for (_, bytes) in [first, second] {
            let packet = survey_v1_wire::decode(&bytes).unwrap();
            assert!(!packet.request);
            assert_advertisement(&packet, &suffixes);
        }

        // After capacity returns, request work resumes normally.
        observe(&host, SOURCE, &wire_packet(true, origin ^ 4, None)?).await?;
        let reply = recv_packet(&host).await?;
        assert!(!reply.request);
        assert_advertisement(&reply, &suffixes);

        caps.epochs.send_modify(|epoch| epoch.seq += 1);
        check_exit("production discovery", &process).await?;
        host.retire().await;
        Ok(())
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn production_cells_source_independent_random_origins() {
    check_discovery(async |executor| {
        let a = caps();
        let b = caps();
        let host_a = Host::new(a.epoch.clone(), recorder())?;
        let host_b = Host::new(b.epoch.clone(), recorder())?;
        let suffixes = vec![tcp(43144)];
        a.view
            .publish(None, host_a.topic(), host_a.native_sink(), &suffixes)?;
        b.view
            .publish(None, host_b.topic(), host_b.native_sink(), &suffixes)?;
        let process_a = launch_cell(&executor, &a).await?;
        let process_b = launch_cell(&executor, &b).await?;
        let first = recv_packet(&host_a).await?;
        let second = recv_packet(&host_b).await?;
        assert_ne!(first.origin, second.origin);

        a.epochs.send_modify(|epoch| epoch.seq += 1);
        b.epochs.send_modify(|epoch| epoch.seq += 1);
        check_exit("production discovery A", &process_a).await?;
        check_exit("production discovery B", &process_b).await?;
        host_a.retire().await;
        host_b.retire().await;
        Ok(())
    })
    .await;
}

struct StatStub;

impl ww::system_capnp::stat::Server for StatStub {}

struct TestMembrane {
    stat: bool,
    include_interfaces: bool,
    include_connectivity: bool,
    interfaces: interfaces::Client,
    connectivity: connectivity::Client,
}

#[allow(refining_impl_trait)]
impl ww::system_capnp::membrane::Server for TestMembrane {
    async fn graft(
        self: Rc<Self>,
        _: ww::system_capnp::membrane::GraftParams,
        mut results: ww::system_capnp::membrane::GraftResults,
    ) -> capnp::Result<()> {
        let mut grant = results.get();
        grant.set_peer_id(b"topic-probe");
        if self.stat {
            grant.set_stat(capnp_rpc::new_client(StatStub));
        }
        let count = u32::from(self.include_interfaces) + u32::from(self.include_connectivity);
        let mut extras = grant.reborrow().init_extras(count);
        let mut index = 0;
        if self.include_interfaces {
            let mut item = extras.reborrow().get(index);
            item.set_name("discovery.interfaces");
            item.init_cap()
                .set_as_capability(self.interfaces.client.clone().hook);
            index += 1;
        }
        if self.include_connectivity {
            let mut item = extras.reborrow().get(index);
            item.set_name("discovery.connectivity");
            item.init_cap()
                .set_as_capability(self.connectivity.client.clone().hook);
        }
        Ok(())
    }
}

async fn spawn_with_membrane(
    executor: &executor::Client,
    membrane: ww::system_capnp::membrane::Client,
) -> capnp::Result<process::Client> {
    let mut spawn = executor.spawn_request();
    spawn.get().set_membrane(membrane);
    let mut args = spawn.get().init_args(2);
    args.set(0, "topic-probe");
    args.set(1, "discovery");
    spawn.send().promise.await?.get()?.get_process()
}

#[tokio::test(flavor = "current_thread")]
async fn production_cell_rejects_broad_membrane_and_missing_extras() {
    check_discovery(async |executor| {
        let caps = caps();
        let host = Host::new(caps.epoch.clone(), recorder())?;
        caps.view
            .publish(None, host.topic(), host.native_sink(), &[tcp(43144)])?;
        for (name, stat, has_interfaces, has_connectivity) in [
            ("broad", true, true, true),
            ("missing-connectivity", false, true, false),
            ("missing-interfaces", false, false, true),
        ] {
            let membrane: ww::system_capnp::membrane::Client =
                capnp_rpc::new_client(TestMembrane {
                    stat,
                    include_interfaces: has_interfaces,
                    include_connectivity: has_connectivity,
                    interfaces: caps.view.client(),
                    connectivity: caps.connectivity.client(),
                });
            let process = spawn_with_membrane(&executor, membrane).await?;
            let wait = tokio::time::timeout(
                Duration::from_secs(5),
                process.wait_request().send().promise,
            )
            .await
            .unwrap_or_else(|_| panic!("Cell did not exit after {name} membrane"))?;
            assert_ne!(
                wait.get()?.get_exit_code(),
                0,
                "{name} membrane was accepted"
            );
        }
        caps.epochs.send_modify(|epoch| epoch.seq += 1);
        host.retire().await;
        Ok(())
    })
    .await;
}
