#![cfg(all(feature = "vencrypt", not(target_arch = "wasm32")))]

use std::sync::Arc;
use std::time::Duration;

use tokio::io::{duplex, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream};
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio_rustls::rustls::{self, ClientConfig, RootCertStore, ServerConfig};
use tokio_rustls::TlsAcceptor;
use vnc::{VencryptConfig, VncClient, VncConnector, VncEncoding, VncError};

const PLAIN: u32 = 256;
const TLS_VNC: u32 = 258;
const X509_VNC: u32 = 261;
const X509_PLAIN: u32 = 262;

struct Tls {
    client: Arc<ClientConfig>,
    acceptor: TlsAcceptor,
}

fn tls() -> Tls {
    // ring lacks post-quantum key exchange, which does not matter for a test.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let generated = rcgen::generate_simple_self_signed(vec!["vnc.test".to_owned()]).unwrap();
    let cert = CertificateDer::from(generated.cert.der().to_vec());
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(generated.key_pair.serialize_der()));

    let mut roots = RootCertStore::empty();
    roots.add(cert.clone()).unwrap();
    let client = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let server = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .unwrap();
    Tls {
        client: Arc::new(client),
        acceptor: TlsAcceptor::from(Arc::new(server)),
    }
}

fn config(tls: &Tls) -> VencryptConfig {
    VencryptConfig::new(tls.client.clone(), "vnc.test".try_into().unwrap())
}

/// RFB 3.8 version exchange, then offer VeNCrypt and the given sub-types.
async fn negotiate(server: &mut DuplexStream, subtypes: &[u32]) -> u32 {
    server.write_all(b"RFB 003.008\n").await.unwrap();
    let mut version = [0; 12];
    server.read_exact(&mut version).await.unwrap();
    server.write_all(&[2, 2, 19]).await.unwrap();
    assert_eq!(server.read_u8().await.unwrap(), 19);

    server.write_all(&[0, 2]).await.unwrap();
    let mut chosen_version = [0; 2];
    server.read_exact(&mut chosen_version).await.unwrap();
    assert_eq!(chosen_version, [0, 2]);
    server.write_u8(0).await.unwrap();
    server.write_u8(subtypes.len() as u8).await.unwrap();
    for subtype in subtypes {
        server.write_u32(*subtype).await.unwrap();
    }
    server.read_u32().await.unwrap()
}

/// SecurityResult OK, then ClientInit / ServerInit for a 64x48 desktop.
async fn accept_session<S: AsyncRead + AsyncWrite + Unpin>(server: &mut S) {
    server.write_u32(0).await.unwrap();
    assert_eq!(server.read_u8().await.unwrap(), 1, "shared flag");
    server.write_u16(64).await.unwrap();
    server.write_u16(48).await.unwrap();
    server
        .write_all(&[32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0])
        .await
        .unwrap();
    server.write_u32(0).await.unwrap();
    server.flush().await.unwrap();
    // SetEncodings and the first update request follow; drain them.
    let mut rest = [0; 64];
    let _ = server.read(&mut rest).await.unwrap();
}

async fn connect(
    client: DuplexStream,
    config: VencryptConfig,
    password: Option<&'static str>,
) -> Result<VncClient, VncError> {
    let mut connector = VncConnector::new(client)
        .set_vencrypt(config)
        .add_encoding(VncEncoding::Raw);
    if let Some(password) = password {
        connector = connector.set_auth_method(async move { Ok(password.to_owned()) });
    }
    let started = tokio::time::timeout(Duration::from_secs(5), connector.build()?.try_start())
        .await
        .expect("handshake timed out")?;
    started.finish()
}

#[tokio::test]
async fn x509_plain_sends_the_credentials_inside_tls() {
    let tls = tls();
    let acceptor = tls.acceptor.clone();
    let (client, mut server) = duplex(64 * 1024);
    let server_task = tokio::spawn(async move {
        assert_eq!(
            negotiate(&mut server, &[X509_VNC, X509_PLAIN]).await,
            X509_PLAIN
        );
        server.write_u8(1).await.unwrap();
        let mut tls = acceptor.accept(server).await.unwrap();
        let user_len = tls.read_u32().await.unwrap() as usize;
        let pass_len = tls.read_u32().await.unwrap() as usize;
        let mut credentials = vec![0; user_len + pass_len];
        tls.read_exact(&mut credentials).await.unwrap();
        assert_eq!(credentials, b"alicesecret");
        accept_session(&mut tls).await;
    });

    let client = connect(client, config(&tls).username("alice"), Some("secret"))
        .await
        .unwrap();
    server_task.await.unwrap();
    let _ = client.close().await;
}

#[tokio::test]
async fn x509_vnc_runs_vnc_authentication_inside_tls() {
    let tls = tls();
    let acceptor = tls.acceptor.clone();
    let (client, mut server) = duplex(64 * 1024);
    let server_task = tokio::spawn(async move {
        assert_eq!(
            negotiate(&mut server, &[X509_PLAIN, X509_VNC]).await,
            X509_VNC
        );
        server.write_u8(1).await.unwrap();
        let mut tls = acceptor.accept(server).await.unwrap();
        tls.write_all(&[7; 16]).await.unwrap();
        tls.flush().await.unwrap();
        let mut response = [0; 16];
        tls.read_exact(&mut response).await.unwrap();
        accept_session(&mut tls).await;
    });

    let client = connect(client, config(&tls), Some("secret")).await.unwrap();
    server_task.await.unwrap();
    let _ = client.close().await;
}

#[tokio::test]
async fn a_certificate_for_another_name_is_rejected() {
    let tls = tls();
    let acceptor = tls.acceptor.clone();
    let (client, mut server) = duplex(64 * 1024);
    let server_task = tokio::spawn(async move {
        negotiate(&mut server, &[X509_VNC]).await;
        server.write_u8(1).await.unwrap();
        assert!(acceptor.accept(server).await.is_err());
    });

    let config = VencryptConfig::new(tls.client.clone(), "other.test".try_into().unwrap());
    let result = connect(client, config, Some("secret"))
        .await
        .err()
        .expect("the handshake must fail");
    assert!(matches!(result, VncError::Tls(_)), "{result:?}");
    server_task.await.unwrap();
}

#[tokio::test]
async fn plaintext_is_refused_unless_allowed() {
    let tls = tls();
    let (client, mut server) = duplex(64 * 1024);
    let server_task = tokio::spawn(async move {
        // The client answers sub-type 0: it cannot go on.
        assert_eq!(negotiate(&mut server, &[PLAIN, TLS_VNC]).await, 0);
    });

    let result = connect(client, config(&tls).username("alice"), Some("secret"))
        .await
        .err()
        .expect("the handshake must fail");
    assert!(matches!(result, VncError::Vencrypt(_)), "{result:?}");
    server_task.await.unwrap();
}

#[tokio::test]
async fn plaintext_works_when_allowed() {
    let tls = tls();
    let (client, mut server) = duplex(64 * 1024);
    let server_task = tokio::spawn(async move {
        assert_eq!(negotiate(&mut server, &[PLAIN]).await, PLAIN);
        // No acknowledgement and no TLS for Plain.
        let user_len = server.read_u32().await.unwrap() as usize;
        let pass_len = server.read_u32().await.unwrap() as usize;
        let mut credentials = vec![0; user_len + pass_len];
        server.read_exact(&mut credentials).await.unwrap();
        assert_eq!(credentials, b"alicesecret");
        accept_session(&mut server).await;
    });

    let config = config(&tls).username("alice").allow_plaintext(true);
    let client = connect(client, config, Some("secret")).await.unwrap();
    server_task.await.unwrap();
    let _ = client.close().await;
}

#[tokio::test]
async fn a_refused_subtype_ends_the_handshake() {
    let tls = tls();
    let (client, mut server) = duplex(64 * 1024);
    let server_task = tokio::spawn(async move {
        negotiate(&mut server, &[X509_VNC]).await;
        server.write_u8(0).await.unwrap();
    });

    let result = connect(client, config(&tls), Some("secret"))
        .await
        .err()
        .expect("the handshake must fail");
    assert!(matches!(result, VncError::Vencrypt(_)), "{result:?}");
    server_task.await.unwrap();
}

#[tokio::test]
async fn a_failed_security_result_carries_the_reason() {
    let tls = tls();
    let acceptor = tls.acceptor.clone();
    let (client, mut server) = duplex(64 * 1024);
    let server_task = tokio::spawn(async move {
        negotiate(&mut server, &[X509_PLAIN]).await;
        server.write_u8(1).await.unwrap();
        let mut tls = acceptor.accept(server).await.unwrap();
        let mut lengths = [0; 8];
        tls.read_exact(&mut lengths).await.unwrap();
        let mut credentials = [0; 11];
        tls.read_exact(&mut credentials).await.unwrap();
        tls.write_u32(1).await.unwrap();
        tls.write_u32(6).await.unwrap();
        tls.write_all(b"denied").await.unwrap();
        tls.flush().await.unwrap();
    });

    let result = connect(client, config(&tls).username("alice"), Some("secret"))
        .await
        .err()
        .expect("the handshake must fail");
    assert!(
        matches!(&result, VncError::General(reason) if reason == "denied"),
        "{result:?}"
    );
    server_task.await.unwrap();
}

#[tokio::test]
async fn a_server_without_vencrypt_is_handled_as_before() {
    let tls = tls();
    let (client, mut server) = duplex(64 * 1024);
    let server_task = tokio::spawn(async move {
        server.write_all(b"RFB 003.008\n").await.unwrap();
        let mut version = [0; 12];
        server.read_exact(&mut version).await.unwrap();
        server.write_all(&[1, 1]).await.unwrap();
        assert_eq!(server.read_u8().await.unwrap(), 1);
        accept_session(&mut server).await;
    });

    let client = connect(client, config(&tls), None).await.unwrap();
    server_task.await.unwrap();
    let _ = client.close().await;
}
