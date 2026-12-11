use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use rcgen::{CertificateParams, DistinguishedName, DnType};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{RootCertStore, ServerConfig};
use tetherly_net::relay::{connect_relay_tls, tls_client_config_with_roots};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

struct Fixture {
    addr: SocketAddr,
    root: CertificateDer<'static>,
}

async fn fixture(names: &[&str]) -> Fixture {
    fixture_with_expired(names, false).await
}

async fn fixture_with_expired(names: &[&str], expired: bool) -> Fixture {
    let mut params =
        CertificateParams::new(names.iter().map(|s| (*s).to_string()).collect::<Vec<_>>())
            .expect("certificate params");
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, names[0]);
    params.distinguished_name = dn;
    if expired {
        params.not_before = rcgen::date_time_ymd(2000, 1, 1);
        params.not_after = rcgen::date_time_ymd(2001, 1, 1);
    }
    let key = rcgen::KeyPair::generate().expect("key");
    let cert = params.self_signed(&key).expect("certificate");
    let cert_der = cert.der().clone();
    let server =
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .expect("TLS 1.3 provider")
            .with_no_client_auth()
            .with_single_cert(
                vec![cert_der.clone()],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())),
            )
            .expect("server config");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let addr = listener.local_addr().expect("listener address");
    let acceptor = TlsAcceptor::from(Arc::new(server));
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let Ok(mut stream) = acceptor.accept(stream).await else {
            // Certificate and hostname rejection is an expected fixture
            // outcome; do not turn it into a detached task panic.
            return;
        };
        let mut request = [0u8; 4];
        if stream.read_exact(&mut request).await.is_ok() {
            let _ = stream.write_all(b"PONG").await;
            let _ = stream.flush().await;
        }
    });
    Fixture {
        addr,
        root: cert_der,
    }
}

fn roots(cert: CertificateDer<'static>) -> RootCertStore {
    let mut store = RootCertStore::empty();
    store.add(cert).expect("root certificate");
    store
}

#[tokio::test]
async fn verified_dns_certificate_succeeds() {
    let fixture = fixture(&["localhost"]).await;
    let config = tls_client_config_with_roots(roots(fixture.root)).expect("client config");
    let endpoint = format!("relay+tls://localhost:{}", fixture.addr.port());
    let mut stream = connect_relay_tls(&endpoint, config, Duration::from_secs(2))
        .await
        .expect("verified TLS connection");
    stream.write_all(b"PING").await.expect("write");
    let mut response = [0u8; 4];
    stream.read_exact(&mut response).await.expect("read");
    assert_eq!(&response, b"PONG");
}

#[tokio::test]
async fn verified_ip_san_certificate_succeeds() {
    let fixture = fixture(&["127.0.0.1"]).await;
    let config = tls_client_config_with_roots(roots(fixture.root)).expect("client config");
    let endpoint = format!("relay+tls://127.0.0.1:{}", fixture.addr.port());
    let stream = connect_relay_tls(&endpoint, config, Duration::from_secs(2))
        .await
        .expect("verified IP SAN TLS connection");
    drop(stream);
}

#[tokio::test]
async fn untrusted_and_mismatched_certificates_fail() {
    let untrusted_fixture = fixture(&["127.0.0.1"]).await;
    let endpoint = format!("relay+tls://127.0.0.1:{}", untrusted_fixture.addr.port());
    let untrusted = tls_client_config_with_roots(RootCertStore::empty()).expect("client config");
    assert!(
        connect_relay_tls(&endpoint, untrusted, Duration::from_secs(2))
            .await
            .is_err()
    );

    let mismatch = fixture(&["relay.test"]).await;
    let endpoint = format!("relay+tls://localhost:{}", mismatch.addr.port());
    let config = tls_client_config_with_roots(roots(mismatch.root)).expect("client config");
    assert!(connect_relay_tls(&endpoint, config, Duration::from_secs(2))
        .await
        .is_err());
}

#[tokio::test]
async fn expired_certificate_fails_even_when_trusted() {
    let expired = fixture_with_expired(&["localhost"], true).await;
    let endpoint = format!("relay+tls://localhost:{}", expired.addr.port());
    let config = tls_client_config_with_roots(roots(expired.root)).expect("client config");
    assert!(connect_relay_tls(&endpoint, config, Duration::from_secs(2))
        .await
        .is_err());
}

#[tokio::test]
async fn tls_endpoint_rejects_plaintext_and_does_not_downgrade() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let addr = listener.local_addr().expect("listener address");
    let endpoint = format!("relay+tls://127.0.0.1:{}", addr.port());
    let config = tls_client_config_with_roots(RootCertStore::empty()).expect("client config");
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept");
        let mut bytes = [0u8; 8];
        let n = tokio::time::timeout(Duration::from_millis(250), stream.read(&mut bytes))
            .await
            .expect("client attempted handshake")
            .expect("read");
        assert_ne!(&bytes[..n], b"TRLY1 ");
    });
    let result = connect_relay_tls(&endpoint, config, Duration::from_secs(2)).await;
    assert!(result.is_err(), "plaintext listener must fail TLS");
    server.await.expect("server task");
}
