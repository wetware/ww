use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn grant(raw: &str) -> HttpDialGrants {
    HttpDialGrants::from(vec![raw.parse::<HttpDialGrant>().unwrap()])
}

fn authorized(raw: &str, url: &str) -> bool {
    grant(raw)
        .client(&Url::parse(url).unwrap(), reqwest::Client::builder())
        .is_ok()
}

#[test]
fn rejects_malformed_grants() {
    for value in [
        "",
        "db:80=127.0.0.1",
        "db:0",
        "db:65536",
        "db:80-81",
        "user@db:443",
        "db:443/path",
        "http://db",
        "pre*fix.example",
        "10.0.0.0/33",
        "[fd00::/129]:443",
    ] {
        assert!(value.parse::<HttpDialGrant>().is_err(), "{value}");
    }
}

#[test]
fn subnet_boundaries_match_only_literal_urls_on_granted_ports() {
    for (raw, url, expected) in [
        ("10.0.0.4/30:8443", "https://10.0.0.3:8443", false),
        ("10.0.0.4/30:8443", "https://10.0.0.4:8443", true),
        ("10.0.0.4/30:8443", "https://10.0.0.7:8443", true),
        ("10.0.0.4/30:8443", "https://10.0.0.8:8443", false),
        ("10.0.0.4/30:8443", "https://10.0.0.5:443", false),
        ("[fd00::4/126]:443", "https://[fd00::3]", false),
        ("[fd00::4/126]:443", "https://[fd00::4]", true),
        ("[fd00::4/126]:443", "https://[fd00::7]", true),
        ("[fd00::4/126]:443", "https://[fd00::8]", false),
        ("[fd00::4/126]:443", "http://[fd00::5]", false),
        ("127.0.0.1", "http://127.0.0.1:8080", true),
        ("127.0.0.1:443", "http://127.0.0.1", false),
        ("127.0.0.1", "http://127.0.0.2", false),
        ("[::1]:443", "https://[::1]", true),
        ("[::1]:443", "https://[::1]:8443", false),
        ("localhost", "http://localhost:8001", true),
        ("LOCALHOST:443", "https://localhost", true),
        ("localhost:443", "http://localhost", false),
        ("*.example.com:443", "https://service.example.com", true),
        ("*.example.com:443", "http://service.example.com", false),
        ("*.example.com:443", "https://notexample.com", false),
        ("*:80", "http://example.com", true),
        ("*:80", "https://example.com", false),
    ] {
        assert_eq!(authorized(raw, url), expected, "{raw} -> {url}");
    }
}

#[tokio::test]
async fn subnet_grant_does_not_authorize_dns_names_resolving_into_it() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = listener.local_addr().unwrap();
    let port = endpoint.port();
    let addresses: Vec<_> = tokio::net::lookup_host(("localhost", port))
        .await
        .unwrap()
        .collect();
    assert!(addresses.contains(&endpoint));
    let grants = grant(&format!("127.0.0.0/8:{port}"));
    let name = Url::parse(&format!("http://localhost:{port}/")).unwrap();
    assert!(grants.client(&name, reqwest::Client::builder()).is_err());
    let upstream = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = [0; 1024];
        assert!(socket.read(&mut buf).await.unwrap() > 0);
        socket
            .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
    });
    let literal = Url::parse(&format!("http://{endpoint}/")).unwrap();
    let response = grants
        .client(&literal, reqwest::Client::builder())
        .unwrap()
        .get(literal)
        .send()
        .await
        .unwrap();
    assert_eq!(response.remote_addr(), Some(endpoint));
    assert_eq!(response.status(), reqwest::StatusCode::NO_CONTENT);
    upstream.await.unwrap();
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
async fn wildcard_grants_exclude_literal_and_resolved_loopback() {
    let grants = grant("*");
    let url = Url::parse("http://[::ffff:127.0.0.1]/").unwrap();
    assert!(grants.client(&url, reqwest::Client::builder()).is_err());
    let addr = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!(
        "http://localhost:{}/",
        addr.local_addr().unwrap().port()
    ))
    .unwrap();
    for raw in ["*", "*.localhost"] {
        let client = grant(raw).client(&url, reqwest::Client::builder()).unwrap();
        let err = client.get(url.clone()).send().await.unwrap_err();
        assert!(
            super::super::EpochGuardedHttpProxy::format_reqwest_error(&err)
                .contains("no external address"),
            "{raw}: {err:?}"
        );
    }
}

#[tokio::test]
async fn redirect_on_same_hostname_requires_a_grant_for_the_next_port() {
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
    let grants = HttpDialGrants::from(vec![
        "*".parse::<HttpDialGrant>().unwrap(),
        format!("localhost:{start_port}").parse().unwrap(),
    ]);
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
    let grants = grant("*.example.com");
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
