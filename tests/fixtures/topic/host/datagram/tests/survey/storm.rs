//! Fixture-local storm measurements for the wire-format review.
use super::*;
use std::{
    net::SocketAddrV4,
    time::{Duration, Instant},
};
use tokio::time::timeout;
use topic_probe::survey_engine::{Codec, Message};
use ww::rpc::topic::{
    datagram::{DatagramLimits, DatagramTopic},
    TopicLimits,
};

const BURST_SOURCE: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 22), 49_001);

fn numbered_peer(id: u32) -> Vec<u8> {
    let mut bytes = vec![0u8; 34];
    bytes[0] = 0x12;
    bytes[1] = 0x20;
    bytes[2..6].copy_from_slice(&id.to_be_bytes());
    for (i, byte) in bytes[6..].iter_mut().enumerate() {
        *byte = (id as u8).wrapping_add(i as u8);
    }
    bytes
}

fn storm_recorder(records: usize) -> Rc<Recorder> {
    let local_peer = PeerId::from_bytes(&numbered_peer(0)).unwrap();
    Rc::new(Recorder {
        local_peer,
        second: Cell::new(0),
        attempts: Cell::default(),
        records: RefCell::default(),
        record_limit: records,
        attempts_per_second: 10_000_000,
        accepted_times: RefCell::default(),
        notify: tokio::sync::Notify::new(),
    })
}

fn storm_limits(queue_messages: usize) -> DatagramLimits {
    DatagramLimits {
        ingress: TopicLimits {
            payload_bytes: MAX_DATA,
            publications_per_second: 10_000_000,
            registrations: 1,
            queue_messages,
            queue_bytes: queue_messages * (6 + MAX_DATA),
        },
        egress_per_second: 10_000_000,
        egress_messages: 16,
        egress_bytes: 16 * MAX_DATA,
    }
}

fn storm_host(recorder: Rc<Recorder>, queue_messages: usize) -> capnp::Result<Host> {
    let epoch = EpochGuard::fixed(Epoch::zero());
    let topic = DatagramTopic::new("same", GROUP, epoch.clone(), storm_limits(queue_messages))?;
    let scope = Rc::new(Scope {
        interface: Rc::new(Interface {
            index: 7,
            local: Ipv4Addr::new(192, 0, 2, 1),
        }),
        group: GROUP,
        port: topic.port(),
        epoch,
        recorder,
    });
    Ok(Host {
        scope,
        topic: Owner::Controlled(topic),
    })
}

fn storm_config(codec: Codec, seed: u64) -> Config {
    let mut config = config(codec, 1, seed);
    config.local_peer = numbered_peer(1_000_000);
    config.local_origin = (seed as u32).rotate_left(11) ^ 0x5a5a_1234;
    config
}

struct SingleCell {
    host: Host,
    cell: SurveyCell,
}

async fn start_single(
    executor: &executor::Client,
    codec: Codec,
    queue_messages: usize,
    records: usize,
    seed: u64,
    configure: impl FnOnce(&mut Config),
) -> capnp::Result<SingleCell> {
    let host = storm_host(storm_recorder(records), queue_messages)?;
    let mut config = storm_config(codec, seed);
    configure(&mut config);
    let mut cell = launch_survey_measured(executor, &host, config, true, false).await?;
    cell.advance_next().await?;
    let _ = drain(&host, codec);
    cell.reset_metrics().await?;
    Ok(SingleCell { host, cell })
}

impl SingleCell {
    async fn finish(self) -> capnp::Result<()> {
        self.cell.exit().await?;
        self.host.retire().await;
        Ok(())
    }
}

fn advertising_bytes(codec: Codec, id: u32, port: u16) -> Vec<u8> {
    encoded(
        codec,
        &Message::Advertisement {
            namespace: SURVEY_NAMESPACE.to_vec(),
            origin: id.wrapping_mul(0x9e37_79b9),
            peer_id: numbered_peer(id),
            tcp_port: port,
        },
    )
}

fn request_bytes(codec: Codec, id: u32) -> Vec<u8> {
    encoded(
        codec,
        &Message::Request {
            namespace: SURVEY_NAMESPACE.to_vec(),
            origin: id.wrapping_mul(0x9e37_79b9),
            peer_id: numbered_peer(id),
        },
    )
}

async fn observe(host: &Host, bytes: &[u8], from: SocketAddrV4) -> capnp::Result<()> {
    host.observe(Packet {
        generation: &host.scope.interface,
        ingress: Some(host.scope.interface.index),
        destination: Some(GROUP),
        source: Some(from),
        truncated: false,
        data: bytes,
    })
    .await
}

fn percentile(values: &mut [u64], percent: usize) -> u64 {
    if values.is_empty() {
        return 0;
    }
    values.sort_unstable();
    let index = ((values.len() - 1) * percent) / 100;
    values[index]
}

fn us(nanos: u64) -> String {
    format!("{:.1}", nanos as f64 / 1_000.0)
}

fn print_metrics(workload: &str, codec: Codec, metrics: MetricsSnapshot, extra: String) {
    println!(
        "STORM workload={workload} codec={codec:?} decode_us={} state_us={} encode_us={} publish_us={} sink_us={} callback_us={} callbacks={} inbound={} publishes={} nominations={} inbox_drops={} {extra}",
        us(metrics.decode_nanos),
        us(metrics.state_nanos),
        us(metrics.encode_nanos),
        us(metrics.publish_nanos),
        us(metrics.sink_nanos),
        us(metrics.callback_nanos),
        metrics.callbacks,
        metrics.inbound,
        metrics.publishes,
        metrics.nominations,
        metrics.inbox_drops,
    );
}

fn record_count(host: &Host) -> usize {
    host.scope.recorder.records.borrow().len()
}

fn record_times(host: &Host) -> Vec<Instant> {
    host.scope.recorder.accepted_times.borrow().clone()
}

async fn wait_records(host: &Host, target: usize) {
    timeout(Duration::from_secs(30), async {
        loop {
            let notified = host.scope.recorder.notify.notified();
            if record_count(host) >= target {
                break;
            }
            notified.await;
        }
    })
    .await
    .expect("timed out waiting for nomination");
}

async fn wait_quiescent_records(host: &Host, idle: Duration, limit: Duration) -> Duration {
    let started = Instant::now();
    let mut last = record_count(host);
    let mut changed = Instant::now();
    loop {
        tokio::time::sleep(Duration::from_millis(2)).await;
        let current = record_count(host);
        if current != last {
            last = current;
            changed = Instant::now();
        } else if changed.elapsed() >= idle {
            return started.elapsed();
        }
        assert!(started.elapsed() < limit, "Cell did not become quiescent");
    }
}

async fn sequential_ads(
    executor: &executor::Client,
    codec: Codec,
    frames: usize,
) -> capnp::Result<()> {
    let mut single = start_single(executor, codec, 64, frames + 8, 101, |_| {}).await?;
    let mut admissions = Vec::with_capacity(frames);
    let mut totals = Vec::with_capacity(frames);
    let mut payload = 0usize;
    let start_records = record_count(&single.host);
    for id in 1..=frames as u32 {
        let bytes = advertising_bytes(codec, id, 43_144);
        payload += bytes.len();
        let target = start_records + id as usize;
        let started = Instant::now();
        observe(&single.host, &bytes, BURST_SOURCE).await?;
        let admitted = started.elapsed().as_nanos() as u64;
        wait_records(&single.host, target).await;
        admissions.push(admitted);
        totals.push(started.elapsed().as_nanos() as u64);
    }
    let metrics = single.cell.report_metrics().await?;
    let elapsed: u64 = totals.iter().sum();
    let throughput = frames as f64 * 1e9 / elapsed as f64;
    let extra = format!(
        "frames={frames} payload_bytes={payload} throughput_per_s={:.0} admission_p50_us={} admission_p95_us={} admission_p99_us={} total_p50_us={} total_p95_us={} total_p99_us={}",
        throughput,
        us(percentile(&mut admissions.clone(), 50)),
        us(percentile(&mut admissions.clone(), 95)),
        us(percentile(&mut admissions.clone(), 99)),
        us(percentile(&mut totals.clone(), 50)),
        us(percentile(&mut totals.clone(), 95)),
        us(percentile(&mut totals.clone(), 99)),
    );
    print_metrics("sequential_ads", codec, metrics, extra);
    single.finish().await
}

async fn sequential_requests(
    executor: &executor::Client,
    codec: Codec,
    frames: usize,
) -> capnp::Result<()> {
    let mut single = start_single(executor, codec, 64, 8, 102, |config| {
        config.timing.request_offsets_ms = vec![0];
        config.timing.reply_delay_max_ms = 0;
    })
    .await?;
    let mut totals = Vec::with_capacity(frames);
    let mut inbound_bytes = 0usize;
    let mut outbound_bytes = 0usize;
    for id in 1..=frames as u32 {
        let bytes = request_bytes(codec, id);
        inbound_bytes += bytes.len();
        let started = Instant::now();
        observe(&single.host, &bytes, BURST_SOURCE).await?;
        let (_destination, raw) = timeout(Duration::from_secs(30), single.host.scope.port.recv())
            .await
            .expect("timed out waiting for reply")?;
        outbound_bytes += raw.len();
        totals.push(started.elapsed().as_nanos() as u64);
    }
    let metrics = single.cell.report_metrics().await?;
    let elapsed: u64 = totals.iter().sum();
    let throughput = frames as f64 * 1e9 / elapsed as f64;
    let extra = format!(
        "frames={frames} inbound_bytes={inbound_bytes} outbound_bytes={outbound_bytes} throughput_per_s={:.0} total_p50_us={} total_p95_us={} total_p99_us={}",
        throughput,
        us(percentile(&mut totals.clone(), 50)),
        us(percentile(&mut totals.clone(), 95)),
        us(percentile(&mut totals.clone(), 99)),
    );
    print_metrics("sequential_requests", codec, metrics, extra);
    single.finish().await
}

async fn burst_ads(
    executor: &executor::Client,
    codec: Codec,
    workload: &str,
    frames: usize,
    queue_messages: usize,
) -> capnp::Result<()> {
    let mut single = start_single(executor, codec, queue_messages, frames + 8, 103, |_| {}).await?;
    let bytes: Vec<Vec<u8>> = (1..=frames as u32)
        .map(|id| advertising_bytes(codec, id, 43_144))
        .collect();
    let payload: usize = bytes.iter().map(Vec::len).sum();
    let start_records = record_count(&single.host);
    let started = Instant::now();
    for frame in &bytes {
        observe(&single.host, frame, BURST_SOURCE).await?;
    }
    let injected = started.elapsed();
    let quiescent = wait_quiescent_records(
        &single.host,
        Duration::from_millis(40),
        Duration::from_secs(60),
    )
    .await;
    let total = started.elapsed();
    let accepted = record_times(&single.host);
    let accepted = &accepted[start_records..];
    let mut intervals: Vec<u64> = accepted
        .windows(2)
        .map(|pair| pair[1].duration_since(pair[0]).as_nanos() as u64)
        .collect();
    if let Some(first) = accepted.first() {
        intervals.push(first.duration_since(started).as_nanos() as u64);
    }
    let convergence = accepted
        .last()
        .map(|last| last.duration_since(started))
        .unwrap_or(injected);
    let metrics = single.cell.report_metrics().await?;
    let processed = metrics.inbound as usize;
    let throughput = processed as f64 / convergence.as_secs_f64().max(1e-9);
    let offered = frames as f64 / injected.as_secs_f64().max(1e-9);
    let dropped = frames.saturating_sub(processed);
    let topic_drops = frames.saturating_sub(metrics.callbacks as usize);
    let inbox_drops = (metrics.callbacks as usize).saturating_sub(processed);
    let extra = format!(
        "frames={frames} queue={queue_messages} payload_bytes={payload} processed={processed} dropped={dropped} topic_drops={topic_drops} cell_inbox_drops={inbox_drops} offered_per_s={offered:.0} processed_per_s={throughput:.0} injection_ms={:.1} quiescent_ms={:.1} total_ms={:.1} convergence_ms={:.1} service_p50_us={} service_p95_us={} service_p99_us={}",
        injected.as_secs_f64() * 1e3,
        quiescent.as_secs_f64() * 1e3,
        total.as_secs_f64() * 1e3,
        convergence.as_secs_f64() * 1e3,
        us(percentile(&mut intervals.clone(), 50)),
        us(percentile(&mut intervals.clone(), 95)),
        us(percentile(&mut intervals.clone(), 99)),
    );
    print_metrics(workload, codec, metrics, extra);
    single.finish().await
}

async fn paced_ads(
    executor: &executor::Client,
    codec: Codec,
    frames: usize,
    batch: usize,
) -> capnp::Result<()> {
    let mut single = start_single(executor, codec, 64, frames + 8, 104, |_| {}).await?;
    let bytes: Vec<Vec<u8>> = (1..=frames as u32)
        .map(|id| advertising_bytes(codec, id, 43_144))
        .collect();
    let payload: usize = bytes.iter().map(Vec::len).sum();
    let start_records = record_count(&single.host);
    let started = Instant::now();
    for chunk in bytes.chunks(batch) {
        let target = record_count(&single.host) + chunk.len();
        for frame in chunk {
            observe(&single.host, frame, BURST_SOURCE).await?;
        }
        wait_records(&single.host, target).await;
    }
    let total = started.elapsed();
    let accepted = record_times(&single.host);
    let accepted = &accepted[start_records..];
    let mut intervals: Vec<u64> = accepted
        .windows(2)
        .map(|pair| pair[1].duration_since(pair[0]).as_nanos() as u64)
        .collect();
    if let Some(first) = accepted.first() {
        intervals.push(first.duration_since(started).as_nanos() as u64);
    }
    let metrics = single.cell.report_metrics().await?;
    let processed = metrics.inbound as usize;
    let throughput = processed as f64 / total.as_secs_f64().max(1e-9);
    let dropped = frames.saturating_sub(processed);
    let extra = format!(
        "frames={frames} batch={batch} payload_bytes={payload} processed={processed} dropped={dropped} processed_per_s={throughput:.0} total_ms={:.1} service_p50_us={} service_p95_us={} service_p99_us={}",
        total.as_secs_f64() * 1e3,
        us(percentile(&mut intervals.clone(), 50)),
        us(percentile(&mut intervals.clone(), 95)),
        us(percentile(&mut intervals.clone(), 99)),
    );
    print_metrics("paced_ads", codec, metrics, extra);
    single.finish().await
}

struct Member {
    host: Host,
    cell: SurveyCell,
    source: SocketAddrV4,
    peer: Vec<u8>,
}

async fn launch_member(
    executor: &executor::Client,
    codec: Codec,
    id: u32,
    source_last: u8,
    seed: u64,
    queue_messages: usize,
) -> capnp::Result<Member> {
    let host = storm_host(storm_recorder(4096), queue_messages)?;
    let mut config = storm_config(codec, seed);
    config.local_peer = numbered_peer(10_000 + id);
    config.tcp_port = 43_144 + (id % 2) as u16;
    let cell = launch_survey_measured(executor, &host, config, true, false).await?;
    Ok(Member {
        host,
        cell,
        source: SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, source_last), 49_001),
        peer: numbered_peer(10_000 + id),
    })
}

fn drain_raw(host: &Host) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let next = host.scope.port.try_recv().unwrap();
        let Some((_, bytes)) = next else {
            break;
        };
        out.push(bytes.to_vec());
    }
    out
}

async fn stop_member(member: Member) -> capnp::Result<()> {
    member.cell.exit().await?;
    member.host.retire().await;
    Ok(())
}

fn sum_metrics(items: &[MetricsSnapshot]) -> MetricsSnapshot {
    let mut total = MetricsSnapshot::default();
    for item in items {
        total.decode_nanos += item.decode_nanos;
        total.state_nanos += item.state_nanos;
        total.encode_nanos += item.encode_nanos;
        total.publish_nanos += item.publish_nanos;
        total.sink_nanos += item.sink_nanos;
        total.callback_nanos += item.callback_nanos;
        total.callbacks += item.callbacks;
        total.inbound += item.inbound;
        total.publishes += item.publishes;
        total.nominations += item.nominations;
        total.inbox_drops += item.inbox_drops;
    }
    total
}

async fn cold_start_cells(
    executor: &executor::Client,
    codec: Codec,
    cells: usize,
) -> capnp::Result<()> {
    let mut members = Vec::new();
    for index in 0..cells {
        members.push(
            launch_member(
                executor,
                codec,
                index as u32 + 1,
                20 + index as u8,
                200 + index as u64,
                512,
            )
            .await?,
        );
    }
    let started = Instant::now();
    let startup = members
        .iter()
        .map(|member| member.cell.next_deadline().unwrap())
        .max()
        .unwrap();
    for member in &mut members {
        let delta = startup - member.cell.now;
        member.cell.advance(delta).await?;
    }
    let mut frames = Vec::new();
    for (index, member) in members.iter().enumerate() {
        for raw in drain_raw(&member.host) {
            frames.push((index, raw));
        }
    }
    let frame_count = frames.len();
    let wire_bytes: usize = frames.iter().map(|(_, raw)| raw.len()).sum();
    let delivered_bytes = wire_bytes * (cells - 1);
    let start_records: Vec<usize> = members
        .iter()
        .map(|member| record_count(&member.host))
        .collect();
    for (from, raw) in frames {
        let source = members[from].source;
        for (to, target) in members.iter().enumerate() {
            if to == from {
                continue;
            }
            observe(&target.host, &raw, source).await?;
        }
    }
    for (index, member) in members.iter().enumerate() {
        wait_records(&member.host, start_records[index] + cells - 1).await;
        for (other, other_member) in members.iter().enumerate() {
            if other != index {
                assert!(has_peer(&member.host, &other_member.peer));
            }
        }
    }
    let wall = started.elapsed();
    let mut snapshots = Vec::new();
    for member in &mut members {
        snapshots.push(member.cell.report_metrics().await?);
    }
    let metrics = sum_metrics(&snapshots);
    let extra = format!(
        "cells={cells} frames={frame_count} wire_bytes={wire_bytes} delivered_bytes={delivered_bytes} wall_ms={:.1} startup_virtual_ms={startup}",
        wall.as_secs_f64() * 1e3
    );
    print_metrics("cold_start_cells", codec, metrics, extra);
    for member in members {
        stop_member(member).await?;
    }
    Ok(())
}

async fn register_newcomer(
    newcomers: &mut Vec<Member>,
    incumbents: &mut [Member; 2],
    newcomer: Member,
) -> capnp::Result<(Duration, usize, usize)> {
    let started = Instant::now();
    let mut newcomer = newcomer;
    let startup = newcomer.cell.next_deadline().unwrap();
    newcomer.cell.advance(startup).await?;
    let frames = drain_raw(&newcomer.host);
    let wire_bytes: usize = frames.iter().map(Vec::len).sum();
    let a_records = record_count(&incumbents[0].host);
    let b_records = record_count(&incumbents[1].host);
    let c_records = record_count(&newcomer.host);
    for raw in &frames {
        observe(&incumbents[0].host, raw, newcomer.source).await?;
        observe(&incumbents[1].host, raw, newcomer.source).await?;
    }
    wait_records(&incumbents[0].host, a_records + 1).await;
    wait_records(&incumbents[1].host, b_records + 1).await;
    for incumbent in incumbents.iter_mut() {
        incumbent.cell.advance_next().await?;
    }
    let mut replies = 0usize;
    let mut reply_bytes = 0usize;
    for incumbent in incumbents.iter() {
        let frames = drain_raw(&incumbent.host);
        for raw in frames {
            replies += 1;
            reply_bytes += raw.len();
            observe(&newcomer.host, &raw, incumbent.source).await?;
        }
    }
    assert_eq!(replies, 2);
    wait_records(&newcomer.host, c_records + 2).await;
    assert!(has_peer(&incumbents[0].host, &newcomer.peer));
    assert!(has_peer(&incumbents[1].host, &newcomer.peer));
    assert!(has_peer(&newcomer.host, &incumbents[0].peer));
    assert!(has_peer(&newcomer.host, &incumbents[1].peer));
    let wall = started.elapsed();
    newcomers.push(newcomer);
    Ok((wall, wire_bytes + reply_bytes, frames.len() + replies))
}

async fn newcomer_churn(executor: &executor::Client, codec: Codec) -> capnp::Result<()> {
    let mut incumbents = [
        launch_member(executor, codec, 1, 20, 301, 512).await?,
        launch_member(executor, codec, 2, 21, 302, 512).await?,
    ];
    let startup = incumbents
        .iter()
        .map(|member| member.cell.next_deadline().unwrap())
        .max()
        .unwrap();
    for member in &mut incumbents {
        member.cell.advance(startup - member.cell.now).await?;
    }
    let mut frames = Vec::new();
    for (index, member) in incumbents.iter().enumerate() {
        for raw in drain_raw(&member.host) {
            frames.push((index, raw));
        }
    }
    let a_records = record_count(&incumbents[0].host);
    let b_records = record_count(&incumbents[1].host);
    for (from, raw) in frames {
        let source = incumbents[from].source;
        for (to, target) in incumbents.iter().enumerate() {
            if to != from {
                observe(&target.host, &raw, source).await?;
            }
        }
    }
    wait_records(&incumbents[0].host, a_records + 1).await;
    wait_records(&incumbents[1].host, b_records + 1).await;
    for member in &mut incumbents {
        member.cell.advance(40).await?;
        let _ = drain_raw(&member.host);
    }
    for member in &mut incumbents {
        member.cell.contact().await?;
        member.cell.advance(1_000).await?;
        assert!(drain_raw(&member.host).is_empty());
        member.cell.reset_metrics().await?;
    }

    let mut newcomers = Vec::new();
    let newcomer = launch_member(executor, codec, 3, 22, 303, 512).await?;
    let (join_wall, join_bytes, join_frames) =
        register_newcomer(&mut newcomers, &mut incumbents, newcomer).await?;
    let a_metrics = incumbents[0].cell.report_metrics().await?;
    let b_metrics = incumbents[1].cell.report_metrics().await?;
    let newcomer_metrics = newcomers.last_mut().unwrap().cell.report_metrics().await?;
    let join_metrics = sum_metrics(&[a_metrics, b_metrics, newcomer_metrics]);
    print_metrics(
        "newcomer_join",
        codec,
        join_metrics,
        format!(
            "frames={join_frames} wire_bytes={join_bytes} wall_ms={:.1}",
            join_wall.as_secs_f64() * 1e3
        ),
    );

    stop_member(newcomers.pop().unwrap()).await?;
    for member in &mut incumbents {
        member.cell.reset_metrics().await?;
    }
    let replacement = launch_member(executor, codec, 4, 23, 304, 512).await?;
    let (replace_wall, replace_bytes, replace_frames) =
        register_newcomer(&mut newcomers, &mut incumbents, replacement).await?;
    let a_metrics = incumbents[0].cell.report_metrics().await?;
    let b_metrics = incumbents[1].cell.report_metrics().await?;
    let replacement_metrics = newcomers.last_mut().unwrap().cell.report_metrics().await?;
    let replace_metrics = sum_metrics(&[a_metrics, b_metrics, replacement_metrics]);
    print_metrics(
        "newcomer_replacement",
        codec,
        replace_metrics,
        format!(
            "frames={replace_frames} wire_bytes={replace_bytes} wall_ms={:.1}",
            replace_wall.as_secs_f64() * 1e3
        ),
    );
    for member in newcomers {
        stop_member(member).await?;
    }
    for member in incumbents {
        stop_member(member).await?;
    }
    Ok(())
}

async fn partition_healing(executor: &executor::Client, codec: Codec) -> capnp::Result<()> {
    let mut a = launch_member(executor, codec, 1, 20, 401, 512).await?;
    let mut b = launch_member(executor, codec, 2, 21, 402, 512).await?;
    let startup = a
        .cell
        .next_deadline()
        .unwrap()
        .max(b.cell.next_deadline().unwrap());
    a.cell.advance(startup).await?;
    b.cell.advance(startup).await?;
    let fa = drain_raw(&a.host);
    let fb = drain_raw(&b.host);
    for raw in &fa {
        observe(&b.host, raw, a.source).await?;
    }
    for raw in &fb {
        observe(&a.host, raw, b.source).await?;
    }
    wait_records(&a.host, 1).await;
    wait_records(&b.host, 1).await;
    a.cell.advance(40).await?;
    b.cell.advance(40).await?;
    let _ = drain_raw(&a.host);
    let _ = drain_raw(&b.host);
    a.cell.contact().await?;
    b.cell.contact().await?;
    a.cell.reset_metrics().await?;
    b.cell.reset_metrics().await?;

    let partition_end = a.cell.now + 40_000;
    let mut dropped_frames = 0usize;
    let mut dropped_bytes = 0usize;
    let mut steps = 0usize;
    while a.cell.now < partition_end {
        let next = a
            .cell
            .next_deadline()
            .unwrap()
            .min(b.cell.next_deadline().unwrap());
        let next = next.min(partition_end);
        assert!(next >= a.cell.now);
        a.cell.advance(next - a.cell.now).await?;
        b.cell.advance(next - b.cell.now).await?;
        for raw in drain_raw(&a.host).into_iter().chain(drain_raw(&b.host)) {
            dropped_frames += 1;
            dropped_bytes += raw.len();
        }
        steps += 1;
        assert!(steps < 100);
    }
    assert!(
        dropped_frames >= 2,
        "partition emitted no refresh advertisements"
    );

    a.cell.reset_metrics().await?;
    b.cell.reset_metrics().await?;
    let a_records = record_count(&a.host);
    let b_records = record_count(&b.host);
    let restore_virtual = a.cell.now;
    let started = Instant::now();
    let mut delivered_frames = 0usize;
    let mut delivered_bytes = 0usize;
    let mut steps = 0usize;
    while record_count(&a.host) == a_records || record_count(&b.host) == b_records {
        let next = a
            .cell
            .next_deadline()
            .unwrap()
            .min(b.cell.next_deadline().unwrap());
        assert!(next >= a.cell.now);
        a.cell.advance(next - a.cell.now).await?;
        b.cell.advance(next - b.cell.now).await?;
        for raw in drain_raw(&a.host) {
            delivered_frames += 1;
            delivered_bytes += raw.len();
            observe(&b.host, &raw, a.source).await?;
        }
        for raw in drain_raw(&b.host) {
            delivered_frames += 1;
            delivered_bytes += raw.len();
            observe(&a.host, &raw, b.source).await?;
        }
        steps += 1;
        assert!(steps < 20);
    }
    let wall = started.elapsed();
    let virtual_heal = a.cell.now - restore_virtual;
    let metrics = sum_metrics(&[
        a.cell.report_metrics().await?,
        b.cell.report_metrics().await?,
    ]);
    print_metrics(
        "partition_healing",
        codec,
        metrics,
        format!(
            "partition_virtual_ms=40000 dropped_frames={dropped_frames} dropped_bytes={dropped_bytes} delivered_frames={delivered_frames} delivered_bytes={delivered_bytes} heal_virtual_ms={virtual_heal} wall_ms={:.1}",
            wall.as_secs_f64() * 1e3
        ),
    );
    stop_member(a).await?;
    stop_member(b).await?;
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "fixture-local Survey storm measurements"]
async fn measure() {
    check(async |executor| {
        // Eight repeated passes. The first two warm the guest module cache
        // and host runtime; report medians from passes 2-7.
        for pass in 0..8 {
            println!("STORM_PASS {pass}");
            for codec in [Codec::CapnpPacked, Codec::Compact] {
                sequential_ads(&executor, codec, 256).await?;
                sequential_requests(&executor, codec, 128).await?;
                burst_ads(&executor, codec, "dense_join_burst", 1024, 2048).await?;
                burst_ads(&executor, codec, "overload_burst", 2048, 64).await?;
                paced_ads(&executor, codec, 1024, 8).await?;
                cold_start_cells(&executor, codec, 2).await?;
                cold_start_cells(&executor, codec, 4).await?;
                cold_start_cells(&executor, codec, 8).await?;
                newcomer_churn(&executor, codec).await?;
                partition_healing(&executor, codec).await?;
            }
        }
        Ok(())
    })
    .await;
}
