//! Opt-in socket tests. No network access in the default fixture suite.
use super::*;
use nix::net::if_::if_nametoindex;
use ww::host::multicast::{self, MulticastTopic};

#[cfg(target_os = "linux")]
mod linux;

struct Link {
    host: Host,
    source: SocketAddrV4,
}

impl Link {
    fn open(
        name: &str,
        local: Ipv4Addr,
        group: SocketAddrV4,
        epoch: EpochGuard,
        recorder: Rc<Recorder>,
    ) -> capnp::Result<Self> {
        let index = if_nametoindex(name).unwrap();
        let interface = multicast::Interface {
            index: index.try_into().unwrap(),
            local,
            prefix_len: if local.is_loopback() { 8 } else { 24 },
        };
        let link = MulticastTopic::open("same", interface, group, epoch.clone(), limits())
            .map_err(|e| Error::failed(e.to_string()))?;
        let source = link.source();
        let scope = Rc::new(Scope {
            interface: Rc::new(Interface { local, index }),
            group,
            port: link.topic().port(),
            epoch,
            recorder,
        });
        let host = Host {
            scope,
            topic: Owner::Multicast(link),
        };
        println!("JOIN index={index} source={source} group={group} ttl=1");
        Ok(Self { host, source })
    }

    async fn retire(self) {
        self.host.retire().await;
    }

    async fn epoch_end(self) {
        let Owner::Multicast(link) = self.host.topic else {
            unreachable!()
        };
        // Do not request shutdown. Only the epoch change can wake the worker.
        link.wait().await.unwrap();
        assert!(self.host.scope.epoch.check().is_err());
        assert!(self.host.scope.port.try_recv().is_err());
    }
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit IPv4 loopback multicast probe"]
async fn loopback() {
    check(async |executor| {
        let (epochs, receiver) = tokio::sync::watch::channel(Epoch::zero());
        let epoch = EpochGuard {
            issued_seq: 0,
            receiver,
        };
        let name = if cfg!(target_os = "macos") {
            "lo0"
        } else {
            "lo"
        };
        let link = Link::open(name, Ipv4Addr::LOCALHOST, GROUP, epoch, recorder())?;
        let listener = Listener::start(&executor, &link.host, None).await?;
        let source = link.source;
        listener.receive(b't', source).await;
        listener.release();
        publish(&listener.topic, &data(7)).await?;
        listener.receive(7, source).await;
        listener.release();
        epochs.send_modify(|e| e.seq += 1);
        link.epoch_end().await;
        listener.probe.command(Command::CheckFailed).await;
        listener.probe.exit().await?;
        let fresh = Link::open(
            name,
            Ipv4Addr::LOCALHOST,
            GROUP,
            EpochGuard::fixed(Epoch::zero()),
            recorder(),
        )?;
        fresh.retire().await;
        for drop_owner in [true, false] {
            let tasks = ww::rpc::local_tasks::LocalTaskScope::enter();
            let link = Link::open(
                name,
                Ipv4Addr::LOCALHOST,
                GROUP,
                EpochGuard::fixed(Epoch::zero()),
                recorder(),
            )?;
            let source = link.source;
            let (grant, _) = link.host.grant();
            let Owner::Multicast(owner) = link.host.topic else {
                unreachable!()
            };
            let mut counts = owner.counts();
            publish(&grant, b"ready").await?;
            // Wait for real I/O, then stop without sending another packet.
            counts.wait_for(|c| c.admitted == 1).await.unwrap();
            if drop_owner {
                drop(owner);
                expect_failure(
                    publish(&grant, b"late").await,
                    CallFailureCode::TargetRevoked,
                );
                // The worker must exit without any executor shutdown signal.
                assert!(counts.changed().await.is_err());
                tasks.shutdown();
            } else {
                tasks.shutdown();
                owner.wait().await.unwrap();
                expect_failure(
                    publish(&grant, b"late").await,
                    CallFailureCode::TargetRevoked,
                );
            }
            tasks.wait().await;
            let _tx = std::net::UdpSocket::bind(source).unwrap();
            let _rx = std::net::UdpSocket::bind(GROUP).unwrap();
            println!("PASS closed idle multicast sockets drop_owner={drop_owner}");
        }
        Ok(())
    })
    .await;
}
