use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[test]
fn internal_grant_requires_one_exact_authority_and_address() {
    for value in [
        "*.example:443=127.0.0.1",
        "db=10.0.0.1",
        "db:80=0.0.0.0",
        "db:80=ff02::1",
        "db:80=255.255.255.255",
        "db:0=::1",
        "db:1234=localhost",
        "db:443/path=::1",
        "user@db:443=::1",
        "127.0.0.1:443=127.0.0.2",
        "db:65536=::1",
    ] {
        assert!(value.parse::<InternalGrant>().is_err(), "{value}");
    }
    let grant = |s: &str| s.parse::<InternalGrant>().unwrap();
    assert_eq!(grant("DB:443=::1").to_string(), "db:443=::1");
    assert_eq!(grant("[::1]:8080=::1").to_string(), "[::1]:8080=::1");
    assert!(HttpDialGrants::new(vec![], vec![grant("db:443=::1"), grant("DB:443=::2")]).is_err());
}

#[test]
fn external_grants_exclude_host_interfaces_and_non_external_addresses() {
    let local = ["8.8.8.8".parse().unwrap()];
    for address in [
        "8.8.8.8",
        "::ffff:8.8.8.8",
        "::ffff:127.0.0.1",
        "127.1.2.3",
        "0.1.2.3",
        "10.1.2.3",
        "172.16.0.1",
        "192.168.11.1",
        "169.254.1.2",
        "100.64.0.1",
        "224.1.2.3",
        "255.255.255.255",
        "::1",
        "::",
        "fc00::1",
        "fe80::1",
        "ff02::1",
        "2002:7f00:1::1",
        "64:ff9b::a00:1",
    ] {
        assert!(
            !external_address(address.parse().unwrap(), &local),
            "{address}"
        );
    }
    for address in ["8.8.4.4", "2606:4700:4700::1111"] {
        assert!(
            external_address(address.parse().unwrap(), &local),
            "{address}"
        );
    }
}

#[tokio::test]
async fn literal_and_resolved_loopback_require_an_internal_grant() {
    let grants = HttpDialGrants::from(vec!["*".into()]);
    let url = Url::parse("http://[::ffff:127.0.0.1]/").unwrap();
    assert!(grants.client(&url, reqwest::Client::builder()).is_err());
    let addr = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!(
        "http://localhost:{}/",
        addr.local_addr().unwrap().port()
    ))
    .unwrap();
    let client = grants.client(&url, reqwest::Client::builder()).unwrap();
    let err = client.get(url).send().await.unwrap_err();
    assert!(
        super::super::EpochGuardedHttpProxy::format_reqwest_error(&err)
            .contains("no external address")
    );
}

#[tokio::test]
async fn redirect_on_same_hostname_does_not_inherit_the_previous_ports_pin() {
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let start = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let start_port = start.local_addr().unwrap().port();
    let target_port = target.local_addr().unwrap().port();
    let start_task = tokio::spawn(async move {
        let (mut client, _) = start.accept().await.unwrap();
        let mut buf = [0; 1024];
        assert!(client.read(&mut buf).await.unwrap() > 0);
        client.write_all(format!("HTTP/1.1 302 Found\r\nLocation: http://localhost:{target_port}/next\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
    });
    let grants = HttpDialGrants::new(
        vec!["*".into()],
        vec![format!("localhost:{start_port}=127.0.0.1").parse().unwrap()],
    )
    .unwrap();
    let url = Url::parse(&format!("http://localhost:{start_port}/")).unwrap();
    let client = grants.client(&url, reqwest::Client::builder()).unwrap();
    let err = client.get(url).send().await.unwrap_err();
    assert!(
        super::super::EpochGuardedHttpProxy::format_reqwest_error(&err)
            .contains("no external address")
    );
    start_task.await.unwrap();
}

#[tokio::test]
#[ignore = "requires outbound Internet access"]
async fn ordinary_external_grant_reaches_public_https_service() {
    let grants = HttpDialGrants::from(vec!["example.com".into()]);
    let url = Url::parse("https://example.com/").unwrap();
    let response = grants
        .client(&url, reqwest::Client::builder())
        .unwrap()
        .get(url)
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success());
}

#[test]
fn connector_only_receives_authorized_fallback_addresses() {
    let candidates: Vec<SocketAddr> = [
        "10.0.5.4:0",
        "[2606:4700:4700::1111]:0",
        "127.1.1.1:0",
        "8.8.8.8:0",
        "1.1.1.1:0",
    ]
    .map(|s| s.parse().unwrap())
    .into();
    let local = ["8.8.8.8".parse().unwrap()];
    let allowed: Vec<_> = external_candidates(candidates.into_iter(), &local)
        .unwrap()
        .collect();
    assert_eq!(
        allowed,
        [
            "[2606:4700:4700::1111]:0".parse().unwrap(),
            "1.1.1.1:0".parse().unwrap()
        ]
    );
}
