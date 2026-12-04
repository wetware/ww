use super::HttpDialGrants;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio_rustls::{rustls, TlsAcceptor};

fn certificate(name: &str) -> (reqwest::Certificate, TlsAcceptor) {
    let identity = rcgen::generate_simple_self_signed(vec![name.to_owned()]).unwrap();
    let cert = identity.cert.der();
    let root = reqwest::Certificate::from_der(cert).unwrap();
    let key = rustls::pki_types::PrivatePkcs8KeyDer::from(identity.key_pair.serialize_der());
    let config = rustls::ServerConfig::builder_with_provider(
        rustls::crypto::ring::default_provider().into(),
    )
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(vec![cert.clone()], key.into())
    .unwrap();
    (root, TlsAcceptor::from(Arc::new(config)))
}

#[tokio::test]
async fn exact_dns_grant_preserves_tls_server_name_certificate_check_and_http_authority() {
    const NAME: &str = "localhost";
    let (root, acceptor) = certificate(NAME);
    let (other_root, other_acceptor) = certificate("other.example");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = listener.local_addr().unwrap();
    let port = endpoint.port();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let tls = acceptor.accept(socket).await.unwrap();
        assert_eq!(tls.get_ref().1.server_name(), Some(NAME));
        let mut reader = BufReader::new(tls);
        let mut authority = None;
        let mut line = String::new();
        loop {
            line.clear();
            assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            if let Some((key, value)) = line.split_once(':') {
                if key.eq_ignore_ascii_case("host") {
                    authority = Some(value.trim().to_owned());
                }
            }
        }
        assert_eq!(authority.unwrap(), format!("{NAME}:{port}"));
        let mut tls = reader.into_inner();
        tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        tls.shutdown().await.unwrap();

        // Keep the URL and peer address. Present a trusted certificate for another name.
        let (socket, _) = listener.accept().await.unwrap();
        assert!(other_acceptor.accept(socket).await.is_err());
    });

    let grants = HttpDialGrants::from(vec![format!("{NAME}:{port}")
        .parse::<super::HttpDialGrant>()
        .unwrap()]);
    let url = reqwest::Url::parse(&format!("https://{NAME}:{port}/")).unwrap();
    let client = grants
        .client(
            &url,
            reqwest::Client::builder()
                .add_root_certificate(root)
                .add_root_certificate(other_root),
        )
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        let response = client.get(url.clone()).send().await.unwrap();
        assert_eq!(response.remote_addr(), Some(endpoint));
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let error = client.get(url).send().await.unwrap_err();
        assert!(error.is_connect(), "{error:?}");
        assert!(
            format!("{error:?}").contains("NotValidForName"),
            "{error:?}"
        );
        server.await.unwrap();
    })
    .await
    .expect("TLS exchange timed out");
}
