//! Fixture-local Survey protocol qualification through ordinary P3 Cells.
use super::*;
use crate::{check_exit, process, production::launch};
use authority::Epoch;
use std::net::{IpAddr, SocketAddr};
use tokio::sync::mpsc;
mod storm;

use topic_probe::{
    survey_engine::{self, Action, Codec, Config, Engine, Message, Timing},
    survey_fixture_capnp::{config as config_capnp, control, Codec as WireCodec},
};

const SURVEY_NAMESPACE: &[u8] = b"wetware";

enum HostCommand {
    Advance(u64),
    Contact,
    Exit,
    ResetMetrics,
    ReportMetrics,
}

#[derive(Clone, Copy, Debug, Default)]
struct MetricsSnapshot {
    decode_nanos: u64,
    state_nanos: u64,
    encode_nanos: u64,
    publish_nanos: u64,
    sink_nanos: u64,
    callback_nanos: u64,
    callbacks: u64,
    inbound: u64,
    publishes: u64,
    nominations: u64,
    inbox_drops: u64,
}

struct SurveyControl {
    commands: tokio::sync::Mutex<mpsc::Receiver<HostCommand>>,
    progress: RefCell<Vec<(u64, u64)>>,
    measurement: RefCell<Option<MetricsSnapshot>>,
    started: tokio::sync::Notify,
}

impl SurveyControl {
    fn new() -> (Rc<Self>, mpsc::Sender<HostCommand>) {
        let (sender, receiver) = mpsc::channel(1);
        (
            Rc::new(Self {
                commands: tokio::sync::Mutex::new(receiver),
                progress: RefCell::default(),
                measurement: RefCell::default(),
                started: tokio::sync::Notify::new(),
            }),
            sender,
        )
    }
}

impl control::Server for SurveyControl {
    async fn next(
        self: Rc<Self>,
        _: control::NextParams,
        mut results: control::NextResults,
    ) -> capnp::Result<()> {
        let command = self.commands.lock().await.recv().await.unwrap();
        let out = results.get();
        match command {
            HostCommand::Advance(ms) => out.init_command().set_advance(ms),
            HostCommand::Contact => out.init_command().set_contact(()),
            HostCommand::Exit => out.init_command().set_exit(()),
            HostCommand::ResetMetrics => out.init_command().set_reset_metrics(()),
            HostCommand::ReportMetrics => out.init_command().set_report_metrics(()),
        }
        Ok(())
    }

    async fn progress(
        self: Rc<Self>,
        params: control::ProgressParams,
        _: control::ProgressResults,
    ) -> capnp::Result<()> {
        let params = params.get()?;
        self.progress
            .borrow_mut()
            .push((params.get_tick(), params.get_next_deadline_ms()));
        self.started.notify_one();
        Ok(())
    }

    async fn report(
        self: Rc<Self>,
        params: control::ReportParams,
        _: control::ReportResults,
    ) -> capnp::Result<()> {
        let metrics = params.get()?.get_metrics()?;
        *self.measurement.borrow_mut() = Some(MetricsSnapshot {
            decode_nanos: metrics.get_decode_nanos(),
            state_nanos: metrics.get_state_nanos(),
            encode_nanos: metrics.get_encode_nanos(),
            publish_nanos: metrics.get_publish_nanos(),
            sink_nanos: metrics.get_sink_nanos(),
            callback_nanos: metrics.get_callback_nanos(),
            callbacks: metrics.get_callbacks(),
            inbound: metrics.get_inbound(),
            publishes: metrics.get_publishes(),
            nominations: metrics.get_nominations(),
            inbox_drops: metrics.get_inbox_drops(),
        });
        Ok(())
    }
}

struct ConfigServer {
    config: Config,
    measure: bool,
    progress: bool,
}

impl config_capnp::Server for ConfigServer {
    async fn get(
        self: Rc<Self>,
        _: config_capnp::GetParams,
        mut results: config_capnp::GetResults,
    ) -> capnp::Result<()> {
        let config = &self.config;
        let timing = &config.timing;
        let mut out = results.get().init_config();
        out.set_peer_id(&config.local_peer);
        out.set_tcp_port(config.tcp_port);
        out.set_origin(config.local_origin);
        out.set_seed(config.seed);
        out.set_namespace(&config.namespace);
        out.set_codec(match config.codec {
            Codec::CapnpPacked => WireCodec::CapnpPacked,
            Codec::Compact => WireCodec::Compact,
        });
        out.set_startup_jitter_max_ms(timing.startup_jitter_max_ms);
        out.set_reply_delay_max_ms(timing.reply_delay_max_ms);
        out.set_refresh_min_ms(timing.refresh_min_ms);
        out.set_refresh_max_ms(timing.refresh_max_ms);
        out.set_suppression(timing.suppression as u16);
        out.set_measure(self.measure);
        out.set_progress(self.progress);
        let offsets = &timing.request_offsets_ms;
        let mut list = out.reborrow().init_request_offsets_ms(offsets.len() as u32);
        for (index, offset) in offsets.iter().enumerate() {
            list.set(index as u32, *offset);
        }
        Ok(())
    }
}

fn peer(byte: u8) -> Vec<u8> {
    let mut bytes = vec![byte; 34];
    bytes[0] = 0x12;
    bytes[1] = 0x20;
    bytes
}

fn config(codec: Codec, local: u8, seed: u64) -> Config {
    Config {
        namespace: SURVEY_NAMESPACE.to_vec(),
        local_peer: peer(local),
        local_origin: u32::from(local) << 24 | 0x00ab_cdef,
        tcp_port: 43_144 + u16::from(local % 2),
        seed,
        codec,
        timing: Timing::default(),
    }
}

struct SurveyCell {
    process: process::Client,
    control: Rc<SurveyControl>,
    commands: mpsc::Sender<HostCommand>,
    now: u64,
    _topic: Topic,
    _revoker: Rc<Revoker>,
}

impl SurveyCell {
    fn progress_len(&self) -> usize {
        self.control.progress.borrow().len()
    }

    fn next_deadline(&self) -> Option<u64> {
        let (_, deadline) = *self.control.progress.borrow().last().unwrap();
        (deadline != u64::MAX).then_some(deadline)
    }

    async fn wait_progress(&self, target: usize) {
        while self.progress_len() < target {
            let notified = self.control.started.notified();
            tokio::select! {
                _ = notified => {}
                wait = self.process.wait_request().send().promise => {
                    let code = wait.and_then(|reply| Ok(reply.get()?.get_exit_code()));
                    panic!("Survey Cell exited before progress {target}: {code:?}");
                }
            }
        }
    }

    async fn advance(&mut self, delta: u64) -> capnp::Result<()> {
        let target = self.progress_len() + 1;
        self.commands
            .send(HostCommand::Advance(delta))
            .await
            .unwrap();
        self.now += delta;
        self.wait_progress(target).await;
        Ok(())
    }

    async fn advance_next(&mut self) -> capnp::Result<u64> {
        let deadline = self.next_deadline().expect("timer disappeared");
        assert!(deadline >= self.now);
        self.advance(deadline - self.now).await?;
        Ok(deadline)
    }

    async fn contact(&mut self) -> capnp::Result<()> {
        let target = self.progress_len() + 1;
        self.commands.send(HostCommand::Contact).await.unwrap();
        self.wait_progress(target).await;
        Ok(())
    }

    async fn exit(&self) -> capnp::Result<()> {
        self.commands.send(HostCommand::Exit).await.unwrap();
        check_exit("survey", &self.process).await
    }

    fn measurement(&self) -> Option<MetricsSnapshot> {
        *self.control.measurement.borrow()
    }

    async fn reset_metrics(&mut self) -> capnp::Result<()> {
        let target = self.progress_len() + 1;
        self.commands.send(HostCommand::ResetMetrics).await.unwrap();
        self.wait_progress(target).await;
        Ok(())
    }

    async fn report_metrics(&mut self) -> capnp::Result<MetricsSnapshot> {
        let target = self.progress_len() + 1;
        self.commands
            .send(HostCommand::ReportMetrics)
            .await
            .unwrap();
        self.wait_progress(target).await;
        Ok(self.measurement().expect("Cell reported metrics"))
    }
}

async fn launch_survey(
    executor: &executor::Client,
    host: &Host,
    config: Config,
) -> capnp::Result<SurveyCell> {
    launch_survey_measured(executor, host, config, false, true).await
}

async fn launch_survey_measured(
    executor: &executor::Client,
    host: &Host,
    config: Config,
    measure: bool,
    progress: bool,
) -> capnp::Result<SurveyCell> {
    let epoch = host.scope.epoch.clone();
    let (topic, revoker) = host.grant();
    let (sink, _) = host.sink();
    let config_client: config_capnp::Client = capnp_rpc::new_client(ConfigServer {
        config,
        measure,
        progress,
    });
    let (control, commands) = SurveyControl::new();
    let control_client: control::Client = capnp_rpc::new_client_from_rc(control.clone());
    let process = launch(
        executor,
        &epoch,
        "survey",
        [
            ("topic", topic.client.clone()),
            ("sink", sink.client.clone()),
            ("config", config_client.client),
            ("control", control_client.client),
        ],
    )
    .await?;
    let cell = SurveyCell {
        process,
        control,
        commands,
        now: 0,
        _topic: topic,
        _revoker: revoker,
    };
    cell.wait_progress(1).await;
    Ok(cell)
}

async fn deliver(
    host: &Host,
    cell: &SurveyCell,
    bytes: &[u8],
    from: SocketAddrV4,
) -> capnp::Result<()> {
    let target = cell.progress_len() + 1;
    host.observe(Packet {
        generation: &host.scope.interface,
        ingress: Some(host.scope.interface.index),
        destination: Some(GROUP),
        source: Some(from),
        truncated: false,
        data: bytes,
    })
    .await?;
    cell.wait_progress(target).await;
    Ok(())
}

fn drain(host: &Host, codec: Codec) -> Vec<(Message, Vec<u8>)> {
    let mut out = Vec::new();
    loop {
        let next = host.scope.port.try_recv().unwrap();
        let Some((destination, bytes)) = next else {
            break;
        };
        assert_eq!(destination, GROUP);
        let message = survey_engine::decode(codec, &bytes).unwrap();
        out.push((message, bytes.to_vec()));
    }
    out
}

fn has_peer(host: &Host, peer: &[u8]) -> bool {
    let target = PeerId::from_bytes(peer).unwrap();
    host.scope
        .recorder
        .records
        .borrow()
        .iter()
        .any(|record| record.peer == target)
}

fn reset_sink(host: &Host, window: u64) {
    host.scope.recorder.records.borrow_mut().clear();
    host.scope.recorder.second.set(window);
    host.scope.recorder.attempts.set((window, 0));
}

fn encoded(codec: Codec, message: &Message) -> Vec<u8> {
    survey_engine::encode(codec, message).unwrap()
}

fn find_seed_with_delayed_reply(config: &Config) -> u64 {
    let request = encoded(
        config.codec,
        &Message::Request {
            namespace: config.namespace.clone(),
            origin: 9,
            peer_id: peer(2),
        },
    );
    let observed = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 22)), 49_001);
    for seed in 0..1000 {
        let mut candidate = config.clone();
        candidate.seed = seed;
        let mut engine = Engine::new(candidate).unwrap();
        let startup = engine.startup_deadline().unwrap();
        let mut actions = Vec::new();
        engine.advance_to(startup, &mut actions);
        actions.clear();
        engine
            .receive(startup, &request, observed, &mut actions)
            .unwrap();
        if !actions
            .iter()
            .any(|action| matches!(action, Action::Publish(Message::Advertisement { .. })))
        {
            return seed;
        }
    }
    panic!("no seed produced a delayed reply");
}

#[tokio::test(flavor = "current_thread")]
async fn codecs_schedule_contact_cancellation_and_framing() {
    check(async |executor| {
        for codec in [Codec::CapnpPacked, Codec::Compact] {
            let recorder = recorder();
            let host = Host::new(EpochGuard::fixed(Epoch::zero()), recorder)?;
            let config = config(codec, 1, 7);
            let mut expected = Engine::new(config.clone()).unwrap();
            let mut cell = launch_survey(&executor, &host, config.clone()).await?;
            let startup = cell.next_deadline().unwrap();
            assert_eq!(expected.next_deadline(), Some(startup));
            assert!(startup <= 14);
            assert_eq!(cell.advance_next().await?, startup);
            let mut expected_actions = Vec::new();
            expected.advance_to(startup, &mut expected_actions);
            assert_eq!(expected_actions.len(), 2);
            assert_eq!(cell.next_deadline(), expected.next_deadline());
            let published = drain(&host, codec);
            assert_eq!(published.len(), 2);
            assert!(matches!(published[0].0, Message::Request { .. }));
            assert!(matches!(
                published[1].0,
                Message::Advertisement { tcp_port, .. } if tcp_port == config.tcp_port
            ));
            for (message, raw) in &published {
                assert_eq!(message.namespace(), SURVEY_NAMESPACE);
                assert_eq!(message.peer_id(), config.local_peer.as_slice());
                assert_eq!(message.origin(), config.local_origin);
                assert_eq!(*raw, encoded(codec, message));
            }
            println!(
                "survey_codec={codec:?} startup_request_bytes={} startup_advertisement_bytes={}",
                published[0].1.len(),
                published[1].1.len()
            );

            let retry = cell.next_deadline().unwrap();
            assert_eq!(retry, startup + 100);
            cell.contact().await?;
            expected.on_contact(startup, &mut expected_actions);
            assert_eq!(cell.next_deadline(), expected.next_deadline());
            let refresh = cell.next_deadline().unwrap();
            assert!((startup + 15_000..=startup + 30_000).contains(&refresh));
            assert_eq!(cell.advance_next().await?, refresh);
            expected.advance_to(refresh, &mut expected_actions);
            assert_eq!(cell.next_deadline(), expected.next_deadline());
            let published = drain(&host, codec);
            assert_eq!(published.len(), 1);
            assert!(matches!(published[0].0, Message::Advertisement { .. }));
            let next_refresh = cell.next_deadline().unwrap();
            assert!((refresh + 15_000..=refresh + 30_000).contains(&next_refresh));

            // A request-only input prompts a randomized advertisement reply.
            let request_now = cell.now;
            let request = encoded(
                codec,
                &Message::Request {
                    namespace: SURVEY_NAMESPACE.to_vec(),
                    origin: 9,
                    peer_id: peer(2),
                },
            );
            deliver(&host, &cell, &request, SOURCE).await?;
            expected
                .receive(
                    request_now,
                    &request,
                    SocketAddr::new(IpAddr::V4(*SOURCE.ip()), SOURCE.port()),
                    &mut expected_actions,
                )
                .unwrap();
            assert_eq!(cell.next_deadline(), expected.next_deadline());
            let mut published = drain(&host, codec);
            if published.is_empty() {
                let deadline = cell.next_deadline().unwrap();
                assert!(deadline >= request_now && deadline <= request_now + 40);
                assert_eq!(cell.advance_next().await?, deadline);
                expected.advance_to(deadline, &mut expected_actions);
                assert_eq!(cell.next_deadline(), expected.next_deadline());
                published = drain(&host, codec);
            }
            assert_eq!(published.len(), 1);
            assert!(matches!(
                published[0].0,
                Message::Advertisement { tcp_port, .. } if tcp_port == config.tcp_port
            ));
            assert!(cell.now <= request_now + 40);
            assert!(host.scope.recorder.records.borrow().is_empty());

            // Passive learning combines the observed source IP with the
            // advertised TCP port.
            let advertisement = encoded(
                codec,
                &Message::Advertisement {
                    namespace: SURVEY_NAMESPACE.to_vec(),
                    origin: 10,
                    peer_id: peer(3),
                    tcp_port: 43_145,
                },
            );
            deliver(&host, &cell, &advertisement, SOURCE).await?;
            assert!(drain(&host, codec).is_empty());
            {
                let records = host.scope.recorder.records.borrow();
                assert_eq!(records.len(), 1);
                assert_eq!(records[0].peer, PeerId::from_bytes(&peer(3)).unwrap());
                assert_eq!(records[0].address, SocketAddrV4::new(*SOURCE.ip(), 43_145));
                assert!(Rc::ptr_eq(&records[0].interface, &host.scope.interface));
            }

            cell.exit().await?;
            host.retire().await;
        }
        Ok(())
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn suppression_malformed_self_duplicates_and_namespace() {
    check(async |executor| {
        for codec in [Codec::CapnpPacked, Codec::Compact] {
            let recorder = recorder();
            let host = Host::new(EpochGuard::fixed(Epoch::zero()), recorder)?;
            let mut config = config(codec, 1, 0);
            config.timing.request_offsets_ms = vec![0];
            config.timing.refresh_min_ms = 15_000;
            config.timing.refresh_max_ms = 15_000;
            config.seed = find_seed_with_delayed_reply(&config);
            let mut cell = launch_survey(&executor, &host, config.clone()).await?;
            let startup = cell.advance_next().await?;
            let published = drain(&host, codec);
            assert_eq!(published.len(), 2);
            reset_sink(&host, 1);

            let request = encoded(
                codec,
                &Message::Request {
                    namespace: SURVEY_NAMESPACE.to_vec(),
                    origin: 9,
                    peer_id: peer(2),
                },
            );
            let request_now = cell.now;
            deliver(&host, &cell, &request, SOURCE).await?;
            assert!(drain(&host, codec).is_empty());
            let reply_deadline = cell.next_deadline().unwrap();
            assert!(reply_deadline > request_now && reply_deadline <= request_now + 40);

            // Malformed traffic changes no timer or nomination state.
            deliver(&host, &cell, &[0xff, 0x00, 0x01], SOURCE).await?;
            assert!(drain(&host, codec).is_empty());
            assert_eq!(cell.next_deadline().unwrap(), reply_deadline);
            assert!(host.scope.recorder.records.borrow().is_empty());

            // Self requests and advertisements do not create a reply, suppress
            // a reply, or nominate the local peer.
            let self_request = encoded(
                codec,
                &Message::Request {
                    namespace: SURVEY_NAMESPACE.to_vec(),
                    origin: config.local_origin,
                    peer_id: config.local_peer.clone(),
                },
            );
            deliver(&host, &cell, &self_request, SOURCE).await?;
            let self_advertisement = encoded(
                codec,
                &Message::Advertisement {
                    namespace: SURVEY_NAMESPACE.to_vec(),
                    origin: config.local_origin,
                    peer_id: config.local_peer.clone(),
                    tcp_port: config.tcp_port,
                },
            );
            deliver(&host, &cell, &self_advertisement, SOURCE).await?;
            assert!(drain(&host, codec).is_empty());
            assert!(host.scope.recorder.records.borrow().is_empty());
            assert_eq!(cell.next_deadline().unwrap(), reply_deadline);

            let wrong_namespace = encoded(
                codec,
                &Message::Advertisement {
                    namespace: b"other".to_vec(),
                    origin: 9,
                    peer_id: peer(4),
                    tcp_port: 43_144,
                },
            );
            deliver(&host, &cell, &wrong_namespace, SOURCE).await?;
            assert!(host.scope.recorder.records.borrow().is_empty());
            assert_eq!(cell.next_deadline().unwrap(), reply_deadline);

            let advertisement = |byte: u8| {
                encoded(
                    codec,
                    &Message::Advertisement {
                        namespace: SURVEY_NAMESPACE.to_vec(),
                        origin: u32::from(byte),
                        peer_id: peer(byte),
                        tcp_port: 43_144,
                    },
                )
            };
            // Three copies from one peer count as one distinct advertisement.
            for _ in 0..3 {
                deliver(&host, &cell, &advertisement(3), SOURCE).await?;
                assert!(drain(&host, codec).is_empty());
                assert_eq!(cell.next_deadline().unwrap(), reply_deadline);
            }
            assert_eq!(host.scope.recorder.records.borrow().len(), 3);
            reset_sink(&host, 2);
            deliver(&host, &cell, &advertisement(4), SOURCE).await?;
            assert_eq!(host.scope.recorder.records.borrow().len(), 1);
            assert_eq!(cell.next_deadline().unwrap(), reply_deadline);
            deliver(&host, &cell, &advertisement(5), SOURCE).await?;
            assert_eq!(host.scope.recorder.records.borrow().len(), 2);
            let next = cell.next_deadline().unwrap();
            assert_ne!(next, reply_deadline);
            assert!(next >= startup + 15_000);
            assert!(drain(&host, codec).is_empty());

            let remaining = reply_deadline - cell.now;
            cell.advance(remaining).await?;
            assert!(drain(&host, codec).is_empty());
            assert!(cell.next_deadline().unwrap() > reply_deadline);

            let refresh = cell.advance_next().await?;
            assert!(refresh >= startup + 15_000);
            let published = drain(&host, codec);
            assert_eq!(published.len(), 1);
            assert!(matches!(published[0].0, Message::Advertisement { .. }));

            cell.exit().await?;
            host.retire().await;
        }
        Ok(())
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn overload_is_rejected_without_automatic_retries() {
    check(async |executor| {
        for codec in [Codec::CapnpPacked, Codec::Compact] {
            let recorder = recorder();
            let host = Host::new(EpochGuard::fixed(Epoch::zero()), recorder)?;
            let mut config = config(codec, 1, 7);
            config.timing.request_offsets_ms = vec![0, 100, 250];
            config.timing.refresh_min_ms = 15_000;
            config.timing.refresh_max_ms = 15_000;
            let mut cell = launch_survey(&executor, &host, config.clone()).await?;
            let startup = cell.advance_next().await?;
            // Leave the two startup publications in the bounded egress queue.
            assert_eq!(cell.next_deadline().unwrap(), startup + 100);
            cell.advance(100).await?;
            assert_eq!(cell.next_deadline().unwrap(), startup + 250);
            let published = drain(&host, codec);
            assert_eq!(published.len(), 2);
            assert!(matches!(published[0].0, Message::Request { .. }));
            assert!(matches!(published[1].0, Message::Advertisement { .. }));
            assert!(drain(&host, codec).is_empty());

            cell.advance(150).await?;
            let published = drain(&host, codec);
            assert_eq!(published.len(), 1);
            assert!(matches!(published[0].0, Message::Request { .. }));
            assert!(cell.next_deadline().unwrap() >= startup + 15_000);

            reset_sink(&host, 3);
            let advertisement = |byte: u8| {
                encoded(
                    codec,
                    &Message::Advertisement {
                        namespace: SURVEY_NAMESPACE.to_vec(),
                        origin: u32::from(byte),
                        peer_id: peer(byte),
                        tcp_port: 43_144,
                    },
                )
            };
            for byte in 10..14 {
                deliver(&host, &cell, &advertisement(byte), SOURCE).await?;
                assert!(drain(&host, codec).is_empty());
            }
            assert_eq!(host.scope.recorder.records.borrow().len(), 3);
            let (_, attempts) = host.scope.recorder.attempts.get();
            assert_eq!(attempts, 4, "rejected nomination must not retry");
            reset_sink(&host, 4);
            deliver(&host, &cell, &advertisement(20), SOURCE).await?;
            assert_eq!(host.scope.recorder.records.borrow().len(), 1);

            let request = encoded(
                codec,
                &Message::Request {
                    namespace: SURVEY_NAMESPACE.to_vec(),
                    origin: 21,
                    peer_id: peer(21),
                },
            );
            let request_now = cell.now;
            deliver(&host, &cell, &request, SOURCE).await?;
            let mut published = drain(&host, codec);
            if published.is_empty() {
                let deadline = cell.advance_next().await?;
                assert!(deadline <= request_now + 40);
                published = drain(&host, codec);
            }
            assert_eq!(published.len(), 1);
            assert!(matches!(published[0].0, Message::Advertisement { .. }));

            cell.exit().await?;
            host.retire().await;
        }
        Ok(())
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn two_cells_discover_through_simulated_topic() {
    check(async |executor| {
        for codec in [Codec::CapnpPacked, Codec::Compact] {
            let epoch = EpochGuard::fixed(Epoch::zero());
            let host_a = Host::new(epoch.clone(), recorder())?;
            let host_b = Host::new(epoch.clone(), recorder())?;
            let source_a = SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 22), 49_001);
            let source_b = SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 23), 49_002);
            let config_a = config(codec, 1, 11);
            let config_b = config(codec, 2, 22);
            let mut cell_a = launch_survey(&executor, &host_a, config_a.clone()).await?;
            let mut cell_b = launch_survey(&executor, &host_b, config_b.clone()).await?;
            let mut frames = 0usize;
            let mut bytes = 0usize;
            let mut deliveries = 0usize;
            let mut rounds = 0;
            loop {
                if has_peer(&host_a, &config_b.local_peer)
                    && has_peer(&host_b, &config_a.local_peer)
                {
                    break;
                }
                let next = cell_a
                    .next_deadline()
                    .unwrap()
                    .min(cell_b.next_deadline().unwrap());
                assert!(cell_a.now <= next && cell_b.now <= next);
                cell_a.advance(next - cell_a.now).await?;
                cell_b.advance(next - cell_b.now).await?;
                let from_a = drain(&host_a, codec);
                let from_b = drain(&host_b, codec);
                frames += from_a.len() + from_b.len();
                for (_, raw) in &from_a {
                    bytes += raw.len();
                    deliveries += 1;
                    deliver(&host_b, &cell_b, raw, source_a).await?;
                }
                for (_, raw) in &from_b {
                    bytes += raw.len();
                    deliveries += 1;
                    deliver(&host_a, &cell_a, raw, source_b).await?;
                }
                rounds += 1;
                assert!(rounds < 20);
            }
            assert!(cell_a.now <= 14 && cell_b.now <= 14);
            {
                let a = host_a.scope.recorder.records.borrow();
                assert_eq!(a.len(), 1);
                assert_eq!(a[0].peer, PeerId::from_bytes(&config_b.local_peer).unwrap());
                assert_eq!(
                    a[0].address,
                    SocketAddrV4::new(*source_b.ip(), config_b.tcp_port)
                );
            }
            {
                let b = host_b.scope.recorder.records.borrow();
                assert_eq!(b.len(), 1);
                assert_eq!(b[0].peer, PeerId::from_bytes(&config_a.local_peer).unwrap());
                assert_eq!(
                    b[0].address,
                    SocketAddrV4::new(*source_a.ip(), config_a.tcp_port)
                );
            }
            println!(
                "survey_codec={codec:?} simulated_frames={frames} simulated_bytes={bytes} publish_rpcs={frames} consume_callbacks={deliveries} sink_submits={} mutual_nomination_ms={}",
                host_a.scope.recorder.records.borrow().len()
                    + host_b.scope.recorder.records.borrow().len(),
                cell_a.now
            );
            assert!(frames >= 4 && bytes >= frames * 40);
            cell_a.exit().await?;
            cell_b.exit().await?;
            host_a.retire().await;
            host_b.retire().await;
        }
        Ok(())
    })
    .await;
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod multicast {
    use super::*;
    use nix::net::if_::if_nametoindex;
    use ww::{
        host::multicast::{self, MulticastTopic},
        rpc::topic::{datagram::DatagramLimits, TopicLimits},
    };

    fn loopback_limits() -> DatagramLimits {
        DatagramLimits {
            ingress: TopicLimits {
                payload_bytes: MAX_DATA,
                publications_per_second: 64,
                registrations: 2,
                queue_messages: 8,
                queue_bytes: 8 * (6 + MAX_DATA),
            },
            egress_per_second: 64,
            egress_messages: 8,
            egress_bytes: 8 * MAX_DATA,
        }
    }

    fn loopback_host(name: &str, epoch: EpochGuard, recorder: Rc<Recorder>) -> capnp::Result<Host> {
        let local = Ipv4Addr::LOCALHOST;
        let index = if_nametoindex(name).unwrap();
        let interface = multicast::Interface {
            index: index.try_into().unwrap(),
            local,
            prefix_len: 8,
        };
        let link = MulticastTopic::open("same", interface, GROUP, epoch.clone(), loopback_limits())
            .map_err(|error| Error::failed(error.to_string()))?;
        let scope = Rc::new(Scope {
            interface: Rc::new(Interface { local, index }),
            group: GROUP,
            port: link.topic().port(),
            epoch,
            recorder,
        });
        Ok(Host {
            scope,
            topic: Owner::Multicast(link),
        })
    }

    async fn wait_mutual(
        cell_a: &SurveyCell,
        cell_b: &SurveyCell,
        host_a: &Host,
        host_b: &Host,
        peer_a: &[u8],
        peer_b: &[u8],
    ) {
        loop {
            let notified_a = cell_a.control.started.notified();
            let notified_b = cell_b.control.started.notified();
            if has_peer(host_a, peer_b) && has_peer(host_b, peer_a) {
                return;
            }
            tokio::select! {
                _ = notified_a => {}
                _ = notified_b => {}
                wait = cell_a.process.wait_request().send().promise => {
                    panic!("Survey Cell A exited before mutual discovery: {:?}", wait.map(|r| r.get().map(|g| g.get_exit_code())));
                }
                wait = cell_b.process.wait_request().send().promise => {
                    panic!("Survey Cell B exited before mutual discovery: {:?}", wait.map(|r| r.get().map(|g| g.get_exit_code())));
                }
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    #[ignore = "explicit IPv4 loopback multicast probe"]
    async fn survey_cells_discover_on_loopback() {
        check(async |executor| {
            let name = if cfg!(target_os = "macos") {
                "lo0"
            } else {
                "lo"
            };
            for codec in [Codec::CapnpPacked, Codec::Compact] {
                let epoch = EpochGuard::fixed(Epoch::zero());
                let host_a = loopback_host(name, epoch.clone(), recorder())?;
                let host_b = loopback_host(name, epoch.clone(), recorder())?;
                let config_a = config(codec, 1, 31);
                let config_b = config(codec, 2, 32);
                let mut cell_a = launch_survey(&executor, &host_a, config_a.clone()).await?;
                let mut cell_b = launch_survey(&executor, &host_b, config_b.clone()).await?;
                let start = cell_a
                    .next_deadline()
                    .unwrap()
                    .max(cell_b.next_deadline().unwrap());
                assert!(start <= 14);
                let wall_start = std::time::Instant::now();
                cell_a.advance(start).await?;
                cell_b.advance(start).await?;
                wait_mutual(&cell_a, &cell_b, &host_a, &host_b, &config_a.local_peer, &config_b.local_peer)
                    .await;
                let elapsed_us = wall_start.elapsed().as_micros();
                {
                    let records = host_a.scope.recorder.records.borrow();
                    let record = records
                        .iter()
                        .find(|record| record.peer == PeerId::from_bytes(&config_b.local_peer).unwrap())
                        .expect("A nominated B");
                    assert_eq!(
                        record.address,
                        SocketAddrV4::new(Ipv4Addr::LOCALHOST, config_b.tcp_port)
                    );
                    assert!(Rc::ptr_eq(&record.interface, &host_a.scope.interface));
                }
                {
                    let records = host_b.scope.recorder.records.borrow();
                    let record = records
                        .iter()
                        .find(|record| record.peer == PeerId::from_bytes(&config_a.local_peer).unwrap())
                        .expect("B nominated A");
                    assert_eq!(
                        record.address,
                        SocketAddrV4::new(Ipv4Addr::LOCALHOST, config_a.tcp_port)
                    );
                    assert!(Rc::ptr_eq(&record.interface, &host_b.scope.interface));
                }
                println!(
                    "survey_codec={codec:?} multicast_loopback=pass a_records={} b_records={} a_progress={} b_progress={} elapsed_us={elapsed_us}",
                    host_a.scope.recorder.records.borrow().len(),
                    host_b.scope.recorder.records.borrow().len(),
                    cell_a.progress_len(),
                    cell_b.progress_len()
                );
                cell_a.exit().await?;
                cell_b.exit().await?;
                host_a.retire().await;
                host_b.retire().await;
            }
            Ok(())
        })
        .await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn revoked_and_retired_grants_stop_admission_and_exit_cleanly() {
    check(async |executor| {
        for codec in [Codec::CapnpPacked, Codec::Compact] {
            for retire_epoch in [false, true] {
                let (epochs, receiver) = tokio::sync::watch::channel(Epoch::zero());
                let epoch = EpochGuard {
                    issued_seq: 0,
                    receiver,
                };
                let host = Host::new(epoch.clone(), recorder())?;
                let mut cell = launch_survey(&executor, &host, config(codec, 1, 7)).await?;
                let startup = cell.advance_next().await?;
                let published = drain(&host, codec);
                assert_eq!(published.len(), 2);
                if retire_epoch {
                    epochs.send_modify(|epoch| epoch.seq += 1);
                } else {
                    cell._revoker.revoke();
                }
                let retry = cell.next_deadline().unwrap();
                assert_eq!(retry, startup + 100);
                cell.advance_next().await?;
                match host.scope.port.try_recv() {
                    Ok(None) => {}
                    Err(error) if enforcement::call_failure_code(&error).is_some() => {}
                    Ok(Some(_)) => panic!("publication admitted after revocation"),
                    Err(error) => panic!("unexpected port error: {error}"),
                }
                assert_eq!(cell.next_deadline().unwrap(), startup + 250);
                cell.exit().await?;
                host.retire().await;
            }
        }
        Ok(())
    })
    .await;
}
