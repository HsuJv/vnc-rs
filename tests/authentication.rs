use aes::cipher::{generic_array::GenericArray, BlockDecrypt, KeyInit};
use md5::{Digest, Md5};
use num_bigint::BigUint;
use std::time::Duration;
use tokio::io::{duplex, AsyncReadExt, AsyncWriteExt, DuplexStream};
use vnc::{PixelFormat, VncConnector, VncEncoding, VncError, VncEvent, VncVersion};

/// Apple's non-standard version string, reported by macOS servers.
const APPLE_VERSION: &[u8; 12] = b"RFB 003.889\n";

/// RFC 2409 Oakley group 2: a 1024-bit (128-byte) prime modulus.
const OAKLEY_GROUP_2: &str = "\
    FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74\
    020BBEA63B139B22514A08798E3404DDEF9519B3CD3A431B302B0A6DF25F1437\
    4FE1356D6D51C245E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7ED\
    EE386BFB5A899FA5AE9F24117C4B1FE649286651ECE65381FFFFFFFFFFFFFFFF";
// Synthetic non-safe 4096-bit prime, generated with OpenSSL, not a Mac capture.
// Unlike a safe-prime fixture, p - 1 has a small factor (3).
const NON_SAFE_PRIME: &str = "\
    EDF568968BF947CA8CD4DE91E8C440577120E4A6FFA7D2ED8921850F70FA5C28\
    97BABD8F9CA3C0DD13125D32CCD3BBED77970D584A786E7F9B14CAEB1CC2690F\
    EBB36CF2673D44E94FF647CF4BB76B6D7CBA3EC1DDBC3AB1E463C7D60F73396F\
    F3F2E377D9AF1C8672C1D50CC45379FD2A4C6135D5E09E3D7F0E44CC90F82D5B\
    FC909B5D55181E170BE1F0496CB13C476FF319989F9623F0E7C7336D4D6E3210\
    790EF06CF354DC7F5BA8921D73716BE4648ECDAACDE22AA7729475CF47DAB5A4\
    68BAC8AC8A4AB13F93DDBE1D830034CDCE1BE0B7669B41ECC2C75392E20125AF\
    12F2265F46F2921E3C610B0CD642BBDB3D16ABFAB5E580216D1AC17E4E9D94BA\
    7F6D7A5667CD3D2A22703119D516E9B1CE3D733AA7B67433833668A24593C835\
    A933B8F6FDC0430D5628984B57FA6F70DBF6D5A9544FDBA704753B4E4C8BE3DA\
    14E7B9B68EC11C2A4F28A8B359CD861C889859579B6F4348C9731611AD184687\
    1BE70884E7B8EF0929FFFB0F882A8848F9B49CFB6C63E2738604648CA2CAAFDB\
    9BEF6B4B4C29B43979D648B7FED82288A443636F9C49E9B50D5639D43EA9B053\
    9308320409F870774614F3E8AEB06C1DFEC64536E1A14FA0E2D6B26F78BE61E1\
    08AA3E8090DEC2EBA611F64550428982CB0AA5F340856E22C7DAAE984535EF27\
    C31ECBDDC76226C9FF13A2F75B50D38EB0281D60FFED4B137F243E2051E10C61";
/// 24 bits per pixel is not a format this client can decode.
const UNSUPPORTED_PIXEL_FORMAT: [u8; 16] =
    [24, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0];
const BGRA_PIXEL_FORMAT: [u8; 16] = [32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0];

fn fixed_width(value: &BigUint, key_len: usize) -> Vec<u8> {
    let bytes = value.to_bytes_be();
    let mut out = vec![0u8; key_len - bytes.len()];
    out.extend(bytes);
    out
}

/// Server half of the type-30 exchange, written against the wire format
/// rather than the library's helpers. Sends `status` and returns the
/// decrypted 128-byte credential block.
async fn serve_ard(
    server: &mut DuplexStream,
    offered: &[u8],
    status: u32,
    prime: &str,
    generator: u16,
) -> [u8; 128] {
    let prime = BigUint::parse_bytes(prime.as_bytes(), 16).unwrap();
    let key_len = prime.to_bytes_be().len();
    // Exercise a small-order peer with the non-safe fixture as well as a
    // conventional group. Structural checks must not imply group strength.
    let private = if key_len == 512 {
        (&prime - 1u8) / 3u8
    } else {
        BigUint::from(0x1234_5678_9abc_def0_u64)
    };
    let public = BigUint::from(generator).modpow(&private, &prime);
    if key_len == 512 {
        assert_ne!(public, BigUint::from(1u8));
        assert_eq!(
            public.modpow(&BigUint::from(3u8), &prime),
            BigUint::from(1u8)
        );
    }

    server.write_all(APPLE_VERSION).await.unwrap();
    let mut version = [0u8; 12];
    server.read_exact(&mut version).await.unwrap();
    // ARD must negotiate 3.8 so the server offers its security-type list.
    assert_eq!(&version, b"RFB 003.008\n");
    server.write_u8(offered.len() as u8).await.unwrap();
    server.write_all(offered).await.unwrap();
    assert_eq!(server.read_u8().await.unwrap(), 30);

    server.write_u16(generator).await.unwrap();
    server.write_u16(key_len as u16).await.unwrap();
    server
        .write_all(&fixed_width(&prime, key_len))
        .await
        .unwrap();
    server
        .write_all(&fixed_width(&public, key_len))
        .await
        .unwrap();

    let mut block = [0u8; 128];
    server.read_exact(&mut block).await.unwrap();
    let mut client_public = vec![0u8; key_len];
    server.read_exact(&mut client_public).await.unwrap();
    let shared = BigUint::from_bytes_be(&client_public).modpow(&private, &prime);
    let key = Md5::digest(fixed_width(&shared, key_len));
    let cipher = aes::Aes128::new(&key);
    for chunk in block.as_chunks_mut::<16>().0 {
        cipher.decrypt_block(GenericArray::from_mut_slice(chunk));
    }
    server.write_u32(status).await.unwrap();
    block
}

fn assert_credentials(block: &[u8; 128], username: &str, password: &str) {
    for (field, value) in [(&block[..64], username), (&block[64..], password)] {
        assert_eq!(&field[..value.len()], value.as_bytes());
        assert_eq!(field[value.len()], 0);
    }
}

async fn send_server_init(server: &mut DuplexStream, pixel_format: [u8; 16]) {
    assert_eq!(server.read_u8().await.unwrap(), 1);
    server.write_u16(4).await.unwrap();
    server.write_u16(2).await.unwrap();
    server.write_all(&pixel_format).await.unwrap();
    server.write_u32(3).await.unwrap();
    server.write_all(b"mac").await.unwrap();
}

#[tokio::test]
async fn ard_login_with_a_custom_pixel_format_reaches_the_first_frame() {
    let (client, mut server) = duplex(4096);
    let server_task = tokio::spawn(async move {
        // Offer the legacy types too: configured ARD must still be chosen.
        let block = serve_ard(
            &mut server,
            &[30, 33, 36, 31, 32, 2, 35],
            0,
            NON_SAFE_PRIME,
            5,
        )
        .await;
        assert_credentials(&block, "user", "p\u{e4}ss");
        send_server_init(&mut server, UNSUPPORTED_PIXEL_FORMAT).await;

        // The caller's format replaces the advertised one.
        let mut set_pixel_format = [0u8; 20];
        server.read_exact(&mut set_pixel_format).await.unwrap();
        assert_eq!(set_pixel_format[..4], [0, 0, 0, 0]);
        assert_eq!(set_pixel_format[4..], BGRA_PIXEL_FORMAT);
        let mut set_encodings = [0u8; 8];
        server.read_exact(&mut set_encodings).await.unwrap();
        assert_eq!(set_encodings, [2, 0, 0, 1, 0, 0, 0, 0]);
        let mut update_request = [0u8; 10];
        server.read_exact(&mut update_request).await.unwrap();
        assert_eq!(update_request, [3, 0, 0, 0, 0, 0, 0, 4, 0, 2]);

        // FramebufferUpdate: one Raw 2x1 rectangle.
        server.write_all(&[0, 0, 0, 1]).await.unwrap();
        server
            .write_all(&[0, 1, 0, 1, 0, 2, 0, 1, 0, 0, 0, 0])
            .await
            .unwrap();
        server.write_all(&[1, 2, 3, 4, 5, 6, 7, 8]).await.unwrap();
        server
    });

    type UnusedAuth = std::future::Ready<Result<String, VncError>>;
    let client = tokio::time::timeout(
        Duration::from_secs(30),
        VncConnector::<_, UnusedAuth>::new(client)
            .set_ard_credentials("user", "p\u{e4}ss")
            .set_pixel_format(PixelFormat::bgra())
            .add_encoding(VncEncoding::Raw)
            .build()
            .unwrap()
            .try_start(),
    )
    .await
    .expect("ARD handshake timed out")
    .unwrap()
    .finish()
    .unwrap();
    assert_eq!(client.server_name(), "mac");

    let frame = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let VncEvent::RawImage(rect, data) = client.recv_event().await.unwrap() {
                return (rect, data);
            }
        }
    })
    .await
    .expect("no first frame");
    assert_eq!(
        (frame.0.x, frame.0.y, frame.0.width, frame.0.height),
        (1, 1, 2, 1)
    );
    assert_eq!(frame.1, [1, 2, 3, 4, 5, 6, 7, 8]);
    let _server = server_task.await.unwrap();
}

#[tokio::test]
async fn unsupported_server_pixel_format_is_rejected_without_a_custom_one() {
    let (client, mut server) = duplex(4096);
    let server_task = tokio::spawn(async move {
        serve_ard(&mut server, &[30, 33, 36, 35], 0, OAKLEY_GROUP_2, 2).await;
        send_server_init(&mut server, UNSUPPORTED_PIXEL_FORMAT).await;
        server
    });
    type UnusedAuth = std::future::Ready<Result<String, VncError>>;
    let result = tokio::time::timeout(
        Duration::from_secs(30),
        VncConnector::<_, UnusedAuth>::new(client)
            .set_ard_credentials("user", "pass")
            .add_encoding(VncEncoding::Raw)
            .build()
            .unwrap()
            .try_start(),
    )
    .await
    .expect("ARD handshake timed out");
    assert!(matches!(result, Err(VncError::WrongPixelFormat)));
    let _server = server_task.await.unwrap();
}

#[tokio::test]
async fn rejected_ard_status_is_a_wrong_password_without_waiting_for_a_reason() {
    for status in [1_u32, 2, u32::MAX] {
        let (client, mut server) = duplex(4096);
        let server_task = tokio::spawn(async move {
            serve_ard(&mut server, &[30], status, OAKLEY_GROUP_2, 2).await;
            // No reason string follows and the connection stays open.
            server
        });
        type UnusedAuth = std::future::Ready<Result<String, VncError>>;
        let result = tokio::time::timeout(
            Duration::from_secs(30),
            VncConnector::<_, UnusedAuth>::new(client)
                .set_ard_credentials("user", "pass")
                .add_encoding(VncEncoding::Raw)
                .build()
                .unwrap()
                .try_start(),
        )
        .await
        .expect("ARD failure waited for a reason string");
        assert!(matches!(result, Err(VncError::WrongPassword)));
        // No ClientInit byte may be sent after authentication fails.
        let mut server = server_task.await.unwrap();
        let mut sent = Vec::new();
        server.read_to_end(&mut sent).await.unwrap();
        assert!(sent.is_empty());
    }
}

#[tokio::test]
async fn unusable_ard_credentials_are_rejected_before_connecting() {
    type UnusedAuth = std::future::Ready<Result<String, VncError>>;
    let build = |username: &str, password: &str| {
        VncConnector::<_, UnusedAuth>::new(duplex(16).0)
            .set_ard_credentials(username, password)
            .add_encoding(VncEncoding::Raw)
            .build()
    };
    let longest = "x".repeat(63);
    assert!(build(&longest, &longest).is_ok());
    // 32 two-byte characters: 64 bytes of UTF-8.
    let multibyte = "\u{e4}".repeat(32);
    for (username, password) in [
        ("x".repeat(64).as_str(), "pass"),
        ("user", "x".repeat(64).as_str()),
        ("user", multibyte.as_str()),
        ("us\0er", "pass"),
        ("user", "pa\0ss"),
    ] {
        assert!(matches!(
            build(username, password),
            Err(VncError::ArdInvalidCredentials(_))
        ));
    }
}

#[tokio::test]
async fn ard_is_never_selected_without_ard_credentials() {
    let (client, mut server) = duplex(256);
    let server_task = tokio::spawn(async move {
        server.write_all(b"RFB 003.008\n").await.unwrap();
        let mut version = [0u8; 12];
        server.read_exact(&mut version).await.unwrap();
        server.write_all(&[2, 30, 2]).await.unwrap();
        assert_eq!(server.read_u8().await.unwrap(), 2);
        server.write_all(&[0; 16]).await.unwrap();
        let mut response = [0u8; 16];
        server.read_exact(&mut response).await.unwrap();
        server.write_u32(1).await.unwrap();
        server.write_u32(2).await.unwrap();
        server.write_all(b"no").await.unwrap();
    });
    let result = tokio::time::timeout(
        Duration::from_secs(1),
        VncConnector::new(client)
            .set_auth_method(async { Ok("test".into()) })
            .add_encoding(VncEncoding::Raw)
            .build()
            .unwrap()
            .try_start(),
    )
    .await
    .expect("security negotiation timed out");
    assert!(matches!(result, Err(VncError::General(reason)) if reason == "no"));
    server_task.await.unwrap();
}

#[tokio::test]
async fn ard_with_a_lower_version_limit_is_rejected() {
    for version in [VncVersion::RFB33, VncVersion::RFB37] {
        let (client, mut server) = duplex(256);
        let server_task = tokio::spawn(async move {
            server.write_all(APPLE_VERSION).await.unwrap();
            // The client reports the conflict before answering the greeting.
            let mut sent = Vec::new();
            server.read_to_end(&mut sent).await.unwrap();
            assert!(sent.is_empty());
        });
        type UnusedAuth = std::future::Ready<Result<String, VncError>>;
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            VncConnector::<_, UnusedAuth>::new(client)
                .set_ard_credentials("user", "pass")
                .set_version(version)
                .add_encoding(VncEncoding::Raw)
                .build()
                .unwrap()
                .try_start(),
        )
        .await
        .expect("version negotiation timed out");
        assert!(matches!(
            result,
            Err(VncError::ArdVersionConflict(limit)) if limit == version
        ));
        server_task.await.unwrap();
    }
}

#[tokio::test]
async fn missing_ard_support_is_reported() {
    let (client, mut server) = duplex(256);
    let server_task = tokio::spawn(async move {
        server.write_all(APPLE_VERSION).await.unwrap();
        let mut version = [0u8; 12];
        server.read_exact(&mut version).await.unwrap();
        assert_eq!(&version, b"RFB 003.008\n");
        // Only Tight is offered: neither ARD nor a legacy method.
        server.write_all(&[1, 16]).await.unwrap();
    });
    let result = tokio::time::timeout(
        Duration::from_secs(1),
        VncConnector::new(client)
            .set_ard_credentials("user", "pass")
            .set_auth_method(async { Ok("test".into()) })
            .add_encoding(VncEncoding::Raw)
            .build()
            .unwrap()
            .try_start(),
    )
    .await
    .expect("security negotiation timed out");
    assert!(matches!(result, Err(VncError::ArdNotOffered)));
    server_task.await.unwrap();
}

#[tokio::test]
async fn ard_without_fallback_credentials_reports_not_offered() {
    let (client, mut server) = duplex(256);
    let server_task = tokio::spawn(async move {
        server.write_all(APPLE_VERSION).await.unwrap();
        let mut version = [0u8; 12];
        server.read_exact(&mut version).await.unwrap();
        // VNC authentication only, and no VNC password was supplied.
        server.write_all(&[1, 2]).await.unwrap();
    });
    type UnusedAuth = std::future::Ready<Result<String, VncError>>;
    let result = tokio::time::timeout(
        Duration::from_secs(1),
        VncConnector::<_, UnusedAuth>::new(client)
            .set_ard_credentials("user", "pass")
            .add_encoding(VncEncoding::Raw)
            .build()
            .unwrap()
            .try_start(),
    )
    .await
    .expect("security negotiation timed out");
    assert!(matches!(result, Err(VncError::ArdNotOffered)));
    server_task.await.unwrap();
}

#[tokio::test]
async fn apple_version_still_downgrades_without_ard() {
    let (client, mut server) = duplex(256);
    let server_task = tokio::spawn(async move {
        server.write_all(APPLE_VERSION).await.unwrap();
        let mut version = [0u8; 12];
        server.read_exact(&mut version).await.unwrap();
        // Without ARD the historical RFC 6143 downgrade applies unchanged.
        assert_eq!(&version, b"RFB 003.003\n");
        server.write_u32(3).await.unwrap();
    });
    let result = tokio::time::timeout(
        Duration::from_secs(1),
        VncConnector::new(client)
            .set_auth_method(async { Ok("test".into()) })
            .add_encoding(VncEncoding::Raw)
            .build()
            .unwrap()
            .try_start(),
    )
    .await
    .expect("security negotiation timed out");
    assert!(matches!(result, Err(VncError::ConnectError)));
    server_task.await.unwrap();
}

#[tokio::test]
async fn failures_finish_without_waiting_for_server_eof() {
    for version in [VncVersion::RFB33, VncVersion::RFB37, VncVersion::RFB38] {
        for password in [false, true] {
            if !password && version != VncVersion::RFB38 {
                continue;
            }
            for status in [1_u32, 2, u32::MAX] {
                let (client, mut server) = duplex(256);
                let greeting: &[u8; 12] = version.into();
                server.write_all(greeting).await.unwrap();
                if version == VncVersion::RFB33 {
                    server.write_u32(2).await.unwrap();
                } else {
                    server
                        .write_all(&[1, if password { 2 } else { 1 }])
                        .await
                        .unwrap();
                }
                if password {
                    server.write_all(&[0; 16]).await.unwrap();
                }
                server.write_u32(status).await.unwrap();
                if status == 1 && version == VncVersion::RFB38 {
                    server.write_u32(6).await.unwrap();
                    server.write_all(b"denied").await.unwrap();
                }
                let result = tokio::time::timeout(
                    Duration::from_secs(1),
                    VncConnector::new(client)
                        .set_auth_method(async { Ok("test".into()) })
                        .set_version(version)
                        .add_encoding(VncEncoding::Raw)
                        .build()
                        .unwrap()
                        .try_start(),
                )
                .await
                .expect("authentication waited for EOF");
                if status == 1 && version != VncVersion::RFB38 {
                    assert!(matches!(result, Err(VncError::WrongPassword)));
                } else {
                    assert!(matches!(result, Err(VncError::General(_))));
                }
                // No ClientInit byte may be sent after authentication fails.
                let mut sent = Vec::new();
                server.read_to_end(&mut sent).await.unwrap();
                assert_eq!(
                    sent.len(),
                    12 + usize::from(version != VncVersion::RFB33) + if password { 16 } else { 0 }
                );
            }
        }
    }
}
