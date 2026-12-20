use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use rcgen::{CertificateParams, DistinguishedName, DnType};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{RootCertStore, ServerConfig};
use tetherly_core::frame::{ping, pong, TYPE_PING, TYPE_PONG};
use tetherly_core::ports::{Clock, MemoryTrustStore, SystemClock};
use tetherly_core::session::LockoutTable;
use tetherly_core::TcpLimiter;
use tetherly_crypto::Identity;
use tetherly_net::relay::{
    connect_relay_tls, load_tls_server_config, relay_accept, relay_dial,
    relay_dial_with_tls_config, relay_register, run_relay_server_with_tls,
    tls_client_config_with_roots, RelayChannel, RelayServerConfig, RelayServerStats, RelayStream,
    RELAY_HANDSHAKE_TIMEOUT,
};
use tetherly_net::session::{accept_session, dial_session, SessionConfig, HANDSHAKE_TIMEOUT};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio_rustls::TlsAcceptor;

struct Fixture {
    addr: SocketAddr,
    root: CertificateDer<'static>,
}

async fn fixture(names: &[&str]) -> Fixture {
    fixture_with_expired(names, false).await
}

async fn fixture_with_expired(names: &[&str], expired: bool) -> Fixture {
    let (server, cert_der) = server_material(names, expired);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let addr = listener.local_addr().expect("listener address");
    let acceptor = TlsAcceptor::from(server);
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

fn server_material(names: &[&str], expired: bool) -> (Arc<ServerConfig>, CertificateDer<'static>) {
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
    (Arc::new(server), cert_der)
}

#[test]
fn tls_server_config_loader_rejects_empty_and_mismatched_pem() {
    let mut params = CertificateParams::new(vec!["localhost".into()]).expect("certificate params");
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, "localhost");
    params.distinguished_name = dn;
    let cert_key = rcgen::KeyPair::generate().expect("certificate key");
    let cert = params.self_signed(&cert_key).expect("certificate");
    let other_key = rcgen::KeyPair::generate().expect("other key");
    let base = std::env::temp_dir().join(format!(
        "tetherly-relay-tls-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    let cert_path = base.with_extension("crt");
    let key_path = base.with_extension("key");
    let empty_path = base.with_extension("empty");
    std::fs::write(&cert_path, cert.pem()).expect("write certificate");
    std::fs::write(&key_path, other_key.serialize_pem()).expect("write key");
    std::fs::write(&empty_path, b"").expect("write empty file");

    assert!(load_tls_server_config(&empty_path, &key_path).is_err());
    assert!(load_tls_server_config(&cert_path, &empty_path).is_err());
    assert!(load_tls_server_config(&cert_path, &key_path).is_err());

    let matching_key_path = base.with_extension("matching.key");
    std::fs::write(&matching_key_path, cert_key.serialize_pem()).expect("write matching key");
    assert!(load_tls_server_config(&cert_path, &matching_key_path).is_ok());

    let duplicate_key_path = base.with_extension("duplicate.key");
    std::fs::write(
        &duplicate_key_path,
        format!("{}{}", cert_key.serialize_pem(), other_key.serialize_pem()),
    )
    .expect("write duplicate keys");
    assert!(load_tls_server_config(&cert_path, &duplicate_key_path).is_err());

    for path in [
        &cert_path,
        &key_path,
        &empty_path,
        &matching_key_path,
        &duplicate_key_path,
    ] {
        std::fs::remove_file(path).expect("remove test file");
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

async fn read_control_line<S>(stream: &mut S) -> String
where
    S: tokio::io::AsyncRead + Unpin,
{
    let mut line = Vec::new();
    loop {
        let mut byte = [0u8; 1];
        stream.read_exact(&mut byte).await.expect("control line");
        line.push(byte[0]);
        if byte[0] == b'\n' {
            break;
        }
        assert!(line.len() <= 512, "control line fixture exceeded bound");
    }
    String::from_utf8(line).expect("ASCII control line")
}

async fn write_control_line<S>(stream: &mut S, line: &str)
where
    S: tokio::io::AsyncWrite + Unpin,
{
    stream
        .write_all(line.as_bytes())
        .await
        .expect("control write");
    stream.flush().await.expect("control flush");
}

async fn open_tls_channel(
    host: &mut RelayStream,
    endpoint: &str,
    client_config: Arc<rustls::ClientConfig>,
    target_device_id: &str,
    channel: RelayChannel,
    token: &str,
) -> (RelayStream, RelayStream) {
    let mut dialer = connect_relay_tls(endpoint, client_config.clone(), Duration::from_secs(2))
        .await
        .expect("TLS dialer connection");
    write_control_line(
        &mut dialer,
        &format!(
            "TRLY1 DIAL {target_device_id} {} {token}\n",
            channel.as_str()
        ),
    )
    .await;

    let incoming = read_control_line(host).await;
    let parts: Vec<&str> = incoming.trim_end().split(' ').collect();
    assert_eq!(
        parts.as_slice().get(0..2),
        Some(["TRLY1", "INCOMING"].as_slice())
    );
    assert_eq!(parts.get(3).copied(), Some(channel.as_str()));
    let rendezvous = parts[2];

    let mut accepter = connect_relay_tls(endpoint, client_config, Duration::from_secs(2))
        .await
        .expect("TLS accepter connection");
    write_control_line(
        &mut accepter,
        &format!("TRLY1 ACCEPT {rendezvous} {token}\n"),
    )
    .await;
    assert_eq!(read_control_line(&mut accepter).await, "TRLY1 OK\n");
    assert_eq!(read_control_line(&mut dialer).await, "TRLY1 OK\n");
    (dialer, accepter)
}

fn noise_config(
    identity: Identity,
    name: &str,
    trust: Arc<Mutex<MemoryTrustStore>>,
    pin: Option<[u8; 8]>,
    resume_only: bool,
    screen_only: bool,
    caps: Option<Vec<String>>,
) -> SessionConfig {
    SessionConfig {
        identity,
        name: name.into(),
        platform: "linux".into(),
        trust,
        lockout: Arc::new(Mutex::new(LockoutTable::default())),
        tcp_limiter: Arc::new(Mutex::new(TcpLimiter::default())),
        pin,
        pin_created_ms: SystemClock.unix_ms(),
        clock: Arc::new(SystemClock),
        handshake_timeout: HANDSHAKE_TIMEOUT,
        hello_override: None,
        resume_only,
        screen_only,
        caps,
        is_relayed: false,
    }
}

async fn prove_tls_noise_channel(
    dialer: RelayStream,
    accepter: RelayStream,
    client_cfg: SessionConfig,
    host_cfg: SessionConfig,
    sequence: u64,
) {
    let peer_addr = SocketAddr::from(([127, 0, 0, 1], 1));
    let host_task = tokio::spawn(async move {
        let mut session = accept_session(accepter, peer_addr, &host_cfg)
            .await
            .expect("TLS relay Noise accept");
        let frame = session.recv_inner().await.expect("TLS relay Noise receive");
        assert_eq!(frame.ty, TYPE_PING);
        session
            .send_inner(pong(sequence))
            .await
            .expect("TLS relay Noise reply");
    });

    let mut client = dial_session(dialer, peer_addr, &client_cfg)
        .await
        .expect("TLS relay Noise dial");
    client
        .send_inner(ping(sequence))
        .await
        .expect("TLS relay Noise send");
    let reply = client.recv_inner().await.expect("TLS relay Noise response");
    assert_eq!(reply.ty, TYPE_PONG);
    assert_eq!(reply.payload, sequence.to_be_bytes());
    host_task.await.expect("TLS relay Noise host task");
}

#[tokio::test]
async fn tls_listener_shares_state_with_plain_listener_and_bridges_bytes() {
    let plain_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("plain listener");
    let plain_addr = plain_listener.local_addr().expect("plain address");
    let tls_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("TLS listener");
    let tls_addr = tls_listener.local_addr().expect("TLS address");
    let (server, root) = server_material(&["localhost"], false);
    let client_config = tls_client_config_with_roots(roots(root.clone())).expect("client config");
    let stats = Arc::new(RelayServerStats::default());
    let cfg = RelayServerConfig {
        token: Some("relay-secret".into()),
        ping_interval: Duration::from_secs(60),
        ..Default::default()
    };
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let server_task = tokio::spawn(run_relay_server_with_tls(
        plain_listener,
        Some((tls_listener, server)),
        cfg,
        shutdown_rx,
        stats.clone(),
    ));

    let endpoint = format!("relay+tls://localhost:{}", tls_addr.port());
    let mut tls_host = connect_relay_tls(&endpoint, client_config.clone(), Duration::from_secs(2))
        .await
        .expect("TLS host connection");
    write_control_line(&mut tls_host, "TRLY1 REGISTER tls-host relay-secret\n").await;
    assert_eq!(read_control_line(&mut tls_host).await, "TRLY1 REGISTERED\n");

    // A TLS dialer can rendezvous with a TLS host through the shared state.
    let mut tls_dialer =
        connect_relay_tls(&endpoint, client_config.clone(), Duration::from_secs(2))
            .await
            .expect("TLS dialer connection");
    write_control_line(
        &mut tls_dialer,
        "TRLY1 DIAL tls-host control relay-secret\n",
    )
    .await;
    let incoming = read_control_line(&mut tls_host).await;
    let parts: Vec<&str> = incoming.trim_end().split(' ').collect();
    assert_eq!(parts.len(), 4);
    assert_eq!(&parts[..2], ["TRLY1", "INCOMING"]);
    assert!(parts[2].len() >= 16);
    assert_eq!(parts[3], "control");
    let rendezvous = parts[2].to_string();

    let mut tls_accept =
        connect_relay_tls(&endpoint, client_config.clone(), Duration::from_secs(2))
            .await
            .expect("TLS accept connection");
    write_control_line(
        &mut tls_accept,
        &format!("TRLY1 ACCEPT {rendezvous} relay-secret\n"),
    )
    .await;
    assert_eq!(read_control_line(&mut tls_accept).await, "TRLY1 OK\n");
    assert_eq!(read_control_line(&mut tls_dialer).await, "TRLY1 OK\n");

    let c2h = b"tls-client-\0payload\xff";
    let h2c = b"tls-host-\0reply\xfe";
    tls_dialer.write_all(c2h).await.expect("TLS client payload");
    let mut got = vec![0u8; c2h.len()];
    tls_accept
        .read_exact(&mut got)
        .await
        .expect("TLS host payload");
    assert_eq!(got, c2h);
    tls_accept.write_all(h2c).await.expect("TLS host reply");
    let mut got = vec![0u8; h2c.len()];
    tls_dialer
        .read_exact(&mut got)
        .await
        .expect("TLS client reply");
    assert_eq!(got, h2c);
    drop(tls_dialer);
    drop(tls_accept);

    // A legacy plaintext dialer can still rendezvous with the TLS host,
    // proving that both listeners use one pending table and host registry.
    let plain_endpoint = plain_addr.to_string();
    let plain_dial = tokio::spawn({
        let plain_endpoint = plain_endpoint.clone();
        async move {
            relay_dial(
                &plain_endpoint,
                "tls-host",
                RelayChannel::File,
                Some("relay-secret"),
                RELAY_HANDSHAKE_TIMEOUT,
            )
            .await
        }
    });
    let incoming = read_control_line(&mut tls_host).await;
    let parts: Vec<&str> = incoming.trim_end().split(' ').collect();
    assert_eq!(parts.len(), 4);
    assert_eq!(parts[3], "file");
    let rendezvous = parts[2];
    let mut tls_accept =
        connect_relay_tls(&endpoint, client_config.clone(), Duration::from_secs(2))
            .await
            .expect("TLS accept for plaintext dialer");
    write_control_line(
        &mut tls_accept,
        &format!("TRLY1 ACCEPT {rendezvous} relay-secret\n"),
    )
    .await;
    assert_eq!(read_control_line(&mut tls_accept).await, "TRLY1 OK\n");
    let (mut plain_dial, _) = plain_dial
        .await
        .expect("plain dial task")
        .expect("plain dial");
    assert_eq!(
        stats
            .active_tunnels
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    plain_dial
        .write_all(b"plain-to-tls")
        .await
        .expect("plain payload");
    let mut got = vec![0u8; 12];
    tls_accept.read_exact(&mut got).await.expect("TLS payload");
    assert_eq!(got, b"plain-to-tls");
    tls_accept
        .write_all(b"tls-to-plain")
        .await
        .expect("TLS reply");
    let mut got = vec![0u8; 12];
    plain_dial.read_exact(&mut got).await.expect("plain reply");
    assert_eq!(got, b"tls-to-plain");
    drop(plain_dial);
    drop(tls_accept);

    // The legacy listener still supports a complete plaintext host/dialer
    // rendezvous while the TLS listener is enabled.
    let mut plain_host = TcpStream::connect(plain_addr)
        .await
        .expect("plain host connection");
    write_control_line(&mut plain_host, "TRLY1 REGISTER plain-host relay-secret\n").await;
    assert_eq!(
        read_control_line(&mut plain_host).await,
        "TRLY1 REGISTERED\n"
    );
    let plain_dial = tokio::spawn({
        let plain_endpoint = plain_endpoint.clone();
        async move {
            relay_dial(
                &plain_endpoint,
                "plain-host",
                RelayChannel::Input,
                Some("relay-secret"),
                RELAY_HANDSHAKE_TIMEOUT,
            )
            .await
        }
    });
    let incoming = read_control_line(&mut plain_host).await;
    let parts: Vec<&str> = incoming.trim_end().split(' ').collect();
    assert_eq!(parts.len(), 4);
    assert_eq!(parts[3], "input");
    let mut plain_accept = TcpStream::connect(plain_addr)
        .await
        .expect("plain accept connection");
    write_control_line(
        &mut plain_accept,
        &format!("TRLY1 ACCEPT {} relay-secret\n", parts[2]),
    )
    .await;
    assert_eq!(read_control_line(&mut plain_accept).await, "TRLY1 OK\n");
    let (mut plain_dial, _) = plain_dial
        .await
        .expect("plain dial task")
        .expect("plain dial");
    plain_dial
        .write_all(b"legacy-plain")
        .await
        .expect("plain payload");
    let mut got = vec![0u8; 12];
    plain_accept
        .read_exact(&mut got)
        .await
        .expect("plain payload read");
    assert_eq!(got, b"legacy-plain");
    drop(plain_dial);
    drop(plain_accept);
    drop(plain_host);

    // Plaintext bytes sent to the TLS listener are rejected at the TLS
    // handshake and never interpreted as TRLY1 control data.
    let mut raw = TcpStream::connect(tls_addr).await.expect("TLS raw socket");
    raw.write_all(b"TRLY1 REGISTER legacy -\n")
        .await
        .expect("raw write");
    let mut bytes = [0u8; 8];
    let result = tokio::time::timeout(Duration::from_secs(1), raw.read(&mut bytes)).await;
    if let Ok(Ok(n)) = result {
        assert!(n == 0 || bytes[0] != b'T');
    }

    assert_eq!(
        stats
            .total_tunnels
            .load(std::sync::atomic::Ordering::Relaxed),
        3
    );
    let _ = shutdown_tx.send(true);
    server_task
        .await
        .expect("relay task join")
        .expect("relay server shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tls_relay_carries_noise_sessions_for_all_channels() {
    let plain_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("plain listener");
    let tls_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("TLS listener");
    let tls_addr = tls_listener.local_addr().expect("TLS address");
    let (server, root) = server_material(&["localhost"], false);
    let client_config = tls_client_config_with_roots(roots(root)).expect("client config");
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let server_task = tokio::spawn(run_relay_server_with_tls(
        plain_listener,
        Some((tls_listener, server)),
        RelayServerConfig {
            token: Some("noise-tls-token".into()),
            ping_interval: Duration::from_secs(60),
            ..Default::default()
        },
        shutdown_rx,
        Arc::new(RelayServerStats::default()),
    ));
    let endpoint = format!("relay+tls://localhost:{}", tls_addr.port());

    let mut host = connect_relay_tls(&endpoint, client_config.clone(), Duration::from_secs(2))
        .await
        .expect("TLS host connection");
    write_control_line(&mut host, "TRLY1 REGISTER noise-host noise-tls-token\n").await;
    assert_eq!(read_control_line(&mut host).await, "TRLY1 REGISTERED\n");

    let host_identity = Identity::from_secrets([0x71; 32], [0x72; 32]);
    let client_identity = Identity::from_secrets([0x81; 32], [0x82; 32]);
    let host_trust = Arc::new(Mutex::new(MemoryTrustStore::default()));
    let client_trust = Arc::new(Mutex::new(MemoryTrustStore::default()));
    let pin = tetherly_core::pin::parse_pin("25170394").expect("test PIN");

    let (control_dialer, control_accepter) = open_tls_channel(
        &mut host,
        &endpoint,
        client_config.clone(),
        "noise-host",
        RelayChannel::Control,
        "noise-tls-token",
    )
    .await;
    prove_tls_noise_channel(
        control_dialer,
        control_accepter,
        noise_config(
            client_identity.clone(),
            "noise-client",
            client_trust.clone(),
            Some(pin),
            false,
            false,
            None,
        ),
        noise_config(
            host_identity.clone(),
            "noise-host",
            host_trust.clone(),
            Some(pin),
            false,
            false,
            None,
        ),
        1,
    )
    .await;

    for (sequence, channel, caps, screen_only) in [
        (2, RelayChannel::Screen, vec!["screen".to_string()], true),
        (3, RelayChannel::Input, vec!["input".to_string()], false),
        (4, RelayChannel::File, vec!["file".to_string()], false),
    ] {
        let (dialer, accepter) = open_tls_channel(
            &mut host,
            &endpoint,
            client_config.clone(),
            "noise-host",
            channel,
            "noise-tls-token",
        )
        .await;
        prove_tls_noise_channel(
            dialer,
            accepter,
            noise_config(
                client_identity.clone(),
                "noise-client",
                client_trust.clone(),
                None,
                true,
                screen_only,
                Some(caps.clone()),
            ),
            noise_config(
                host_identity.clone(),
                "noise-host",
                host_trust.clone(),
                None,
                true,
                screen_only,
                Some(caps),
            ),
            sequence,
        )
        .await;
    }

    drop(host);
    shutdown_tx.send(true).expect("relay shutdown");
    server_task
        .await
        .expect("relay task join")
        .expect("relay server shutdown");
}

async fn assert_bidirectional_bridge<A, B>(a: &mut A, b: &mut B, a_to_b: &[u8], b_to_a: &[u8])
where
    A: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    B: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    a.write_all(a_to_b).await.expect("bridge a->b write");
    a.flush().await.expect("bridge a->b flush");
    let mut got = vec![0u8; a_to_b.len()];
    b.read_exact(&mut got).await.expect("bridge a->b read");
    assert_eq!(got, a_to_b);

    b.write_all(b_to_a).await.expect("bridge b->a write");
    b.flush().await.expect("bridge b->a flush");
    let mut got = vec![0u8; b_to_a.len()];
    a.read_exact(&mut got).await.expect("bridge b->a read");
    assert_eq!(got, b_to_a);
}

async fn verify_plain_bridge(
    plain_endpoint: &str,
    host_id: &str,
    token: &str,
    c2h: &[u8],
    h2c: &[u8],
) {
    let mut host = relay_register(
        plain_endpoint,
        host_id,
        Some(token),
        RELAY_HANDSHAKE_TIMEOUT,
    )
    .await
    .expect("plain host register");
    let dial_endpoint = plain_endpoint.to_string();
    let dial_host = host_id.to_string();
    let dial_token = token.to_string();
    let dial_task = tokio::spawn(async move {
        relay_dial(
            &dial_endpoint,
            &dial_host,
            RelayChannel::Control,
            Some(&dial_token),
            RELAY_HANDSHAKE_TIMEOUT,
        )
        .await
    });

    let (rdv_id, ch) = host.next_incoming().await.expect("plain incoming");
    assert_eq!(ch, RelayChannel::Control);
    let mut accepted = relay_accept(
        plain_endpoint,
        &rdv_id,
        Some(token),
        RELAY_HANDSHAKE_TIMEOUT,
    )
    .await
    .expect("plain accept");
    let (mut dialed, _) = dial_task
        .await
        .expect("plain dial join")
        .expect("plain dial");

    assert_bidirectional_bridge(&mut dialed, &mut accepted, c2h, h2c).await;
    drop(dialed);
    drop(accepted);
    drop(host);
}

#[tokio::test]
async fn tls_listener_rollback_to_plain_only_preserves_legacy_and_rejects_tls() {
    let plain_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("plain listener");
    let plain_addr = plain_listener.local_addr().expect("plain address");
    let tls_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("TLS listener");
    let tls_addr = tls_listener.local_addr().expect("TLS address");
    let (server, root) = server_material(&["localhost"], false);
    let client_config = tls_client_config_with_roots(roots(root)).expect("client config");
    let token = "rollback-relay-secret";
    let cfg = RelayServerConfig {
        token: Some(token.into()),
        ping_interval: Duration::from_secs(60),
        ..Default::default()
    };
    let stats = Arc::new(RelayServerStats::default());
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let server_task = tokio::spawn(run_relay_server_with_tls(
        plain_listener,
        Some((tls_listener, server)),
        cfg.clone(),
        shutdown_rx,
        stats.clone(),
    ));

    let tls_endpoint = format!("relay+tls://localhost:{}", tls_addr.port());
    let mut tls_host =
        connect_relay_tls(&tls_endpoint, client_config.clone(), Duration::from_secs(2))
            .await
            .expect("TLS host connection");
    write_control_line(
        &mut tls_host,
        &format!("TRLY1 REGISTER rollback-tls-host {token}\n"),
    )
    .await;
    assert_eq!(read_control_line(&mut tls_host).await, "TRLY1 REGISTERED\n");
    let (mut tls_dialer, mut tls_accepter) = open_tls_channel(
        &mut tls_host,
        &tls_endpoint,
        client_config.clone(),
        "rollback-tls-host",
        RelayChannel::Control,
        token,
    )
    .await;
    assert_bidirectional_bridge(
        &mut tls_dialer,
        &mut tls_accepter,
        b"dual-tls-c2h\0\xff",
        b"dual-tls-h2c\xfe",
    )
    .await;
    drop(tls_dialer);
    drop(tls_accepter);
    drop(tls_host);

    let plain_endpoint = plain_addr.to_string();
    verify_plain_bridge(
        &plain_endpoint,
        "rollback-plain-host-dual",
        token,
        b"dual-plain-c2h\0\xaa",
        b"dual-plain-h2c\xbb",
    )
    .await;
    assert_eq!(
        stats
            .total_tunnels
            .load(std::sync::atomic::Ordering::Relaxed),
        2
    );

    shutdown_tx.send(true).expect("dual server shutdown signal");
    server_task
        .await
        .expect("dual server task join")
        .expect("dual server shutdown");

    // Restart on the same legacy plaintext address with TLS disabled (rollback mode).
    let rollback_listener = TcpListener::bind(plain_addr)
        .await
        .expect("rollback plain listener");
    let rollback_stats = Arc::new(RelayServerStats::default());
    let (rollback_shutdown_tx, rollback_shutdown_rx) = watch::channel(false);
    let rollback_task = tokio::spawn(run_relay_server_with_tls(
        rollback_listener,
        None,
        cfg,
        rollback_shutdown_rx,
        rollback_stats.clone(),
    ));

    // (a) Disabled TLS port fails cleanly without hanging or panicking.
    let disabled_tls =
        connect_relay_tls(&tls_endpoint, client_config.clone(), Duration::from_secs(1)).await;
    assert!(
        disabled_tls.is_err(),
        "disabled TLS port must fail cleanly after rollback"
    );

    // (b) Attempting TLS against the legacy plain port fails at handshake with no TRLY1 downgrade.
    let plain_as_tls_endpoint = format!("relay+tls://localhost:{}", plain_addr.port());
    let plain_as_tls = connect_relay_tls(
        &plain_as_tls_endpoint,
        client_config,
        Duration::from_millis(500),
    )
    .await;
    assert!(
        plain_as_tls.is_err(),
        "TLS client pointed at plain port must fail handshake without plaintext downgrade"
    );
    assert_eq!(
        rollback_stats
            .total_tunnels
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );

    // (c) Legacy plaintext host + dialer continue working cleanly after rollback.
    verify_plain_bridge(
        &plain_endpoint,
        "rollback-plain-host-after",
        token,
        b"rollback-plain-c2h\0\xcc",
        b"rollback-plain-h2c\xdd",
    )
    .await;
    assert_eq!(
        rollback_stats
            .total_tunnels
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );

    rollback_shutdown_tx
        .send(true)
        .expect("rollback shutdown signal");
    rollback_task
        .await
        .expect("rollback task join")
        .expect("rollback server shutdown");
}

#[tokio::test]
async fn tls_listener_enforces_token_and_redacts_secret_on_error() {
    let secret = "super-secret-relay-tok-987654";
    let plain_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("plain listener");
    let tls_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("TLS listener");
    let tls_addr = tls_listener.local_addr().expect("TLS address");
    let (server, root) = server_material(&["localhost"], false);
    let client_config = tls_client_config_with_roots(roots(root)).expect("client config");
    let stats = Arc::new(RelayServerStats::default());
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let server_task = tokio::spawn(run_relay_server_with_tls(
        plain_listener,
        Some((tls_listener, server)),
        RelayServerConfig {
            token: Some(secret.into()),
            ping_interval: Duration::from_secs(60),
            ..Default::default()
        },
        shutdown_rx,
        stats.clone(),
    ));

    let endpoint = format!("relay+tls://localhost:{}", tls_addr.port());
    for line in [
        "TRLY1 REGISTER bad-host wrong-token\n",
        "TRLY1 REGISTER bad-host -\n",
        "TRLY1 DIAL bad-host control wrong-token\n",
    ] {
        let mut conn = connect_relay_tls(&endpoint, client_config.clone(), Duration::from_secs(2))
            .await
            .expect("TLS connection for auth rejection check");
        write_control_line(&mut conn, line).await;
        let resp = read_control_line(&mut conn).await;
        assert!(
            resp.starts_with("TRLY1 ERR "),
            "expected TRLY1 ERR for {line:?}, got {resp:?}"
        );
        assert!(
            !resp.contains("REGISTERED"),
            "rejected command must never return REGISTERED: {resp:?}"
        );
        assert!(
            !resp.contains(secret),
            "relay error line leaked configured secret"
        );
    }
    assert_eq!(
        stats
            .auth_rejections
            .load(std::sync::atomic::Ordering::Relaxed),
        3
    );

    let err = relay_dial_with_tls_config(
        &endpoint,
        "bad-host",
        RelayChannel::Control,
        Some("wrong-token"),
        Duration::from_secs(2),
        client_config,
    )
    .await
    .expect_err("relay_dial_with_tls_config with wrong token must fail");
    assert!(
        matches!(
            &err,
            tetherly_net::NetError::Io(io_err)
                if io_err.kind() == std::io::ErrorKind::PermissionDenied
        ),
        "expected PermissionDenied (bad_token) after TLS verification succeeded, got: {err:?}"
    );
    let display = err.to_string();
    assert!(
        display.contains("bad_token"),
        "expected bad_token error after TLS verification succeeded: {display}"
    );
    assert!(
        !display.contains(secret),
        "relay_dial Display error leaked configured secret: {display}"
    );
    assert!(
        !display.contains("wrong-token"),
        "relay_dial Display error leaked presented token: {display}"
    );
    assert_eq!(
        stats
            .auth_rejections
            .load(std::sync::atomic::Ordering::Relaxed),
        4
    );

    shutdown_tx.send(true).expect("relay shutdown");
    server_task
        .await
        .expect("relay task join")
        .expect("relay server shutdown");
}
