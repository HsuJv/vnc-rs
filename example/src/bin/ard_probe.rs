//! Apple Remote Desktop (ARD / RFB security type 30) probe.
//!
//! Usage:
//!   ard_probe <host[:port]> [--connect <username> --password-stdin] [--encoding <name>] [-v|-vv]
//!
//! Without `--connect` this only performs the version exchange and prints the
//! security types the server offers, which tells whether type 30 (ARD) is
//! available at all. With `--connect` it runs the full ARD flow through the
//! library and reports whether authentication and the first frame succeed.

use std::{
    sync::{
        atomic::{AtomicU16, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use anyhow::{bail, Context, Result};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tracing::{field::Visit, Event, Level, Subscriber};
use tracing_subscriber::{filter, layer::SubscriberExt, util::SubscriberInitExt, Layer};
use vnc::{PixelFormat, VncConnector, VncEncoding, VncError, VncEvent, X11Event};

const APPLE_VERSION: &[u8; 12] = b"RFB 003.889\n";
const DEFAULT_PORT: u16 = 5900;
const ENCODINGS: [(&str, VncEncoding); 9] = [
    ("raw", VncEncoding::Raw),
    ("copyrect", VncEncoding::CopyRect),
    ("tight", VncEncoding::Tight),
    ("trle", VncEncoding::Trle),
    ("zrle", VncEncoding::Zrle),
    ("cursor", VncEncoding::CursorPseudo),
    ("desktop-size", VncEncoding::DesktopSizePseudo),
    ("last-rect", VncEncoding::LastRectPseudo),
    (
        "extended-desktop-size",
        VncEncoding::ExtendedDesktopSizePseudo,
    ),
];

#[derive(Clone, Default)]
struct DecodedEncodings(Arc<AtomicU16>);

impl DecodedEncodings {
    fn contains(&self, encoding: VncEncoding) -> bool {
        ENCODINGS.iter().enumerate().any(|(index, (_, candidate))| {
            *candidate == encoding && self.0.load(Ordering::Relaxed) & (1 << index) != 0
        })
    }

    fn names(&self) -> Vec<&'static str> {
        ENCODINGS
            .iter()
            .filter(|(_, encoding)| self.contains(*encoding))
            .map(|(name, _)| *name)
            .collect()
    }
}

impl Visit for DecodedEncodings {
    fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
        if field.name() == "decoded_encoding" {
            if let Some(index) = ENCODINGS
                .iter()
                .position(|(_, encoding)| i64::from(*encoding as i32) == value)
            {
                self.0.fetch_or(1 << index, Ordering::Relaxed);
            }
        }
    }

    fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
}

impl<S: Subscriber> Layer<S> for DecodedEncodings {
    fn on_event(&self, event: &Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        event.record(&mut self.clone());
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ProbeOutcome {
    Passed,
    NotObserved,
}

fn usage() -> ! {
    eprintln!(
        "usage: ard_probe <host[:port]> [--connect <username> --password-stdin] [--encoding <name>] [-v|-vv]\n\
         \n\
           (no --connect)  print the server version and offered security types\n\
           --connect       run the full ARD connection and wait for a first frame\n\
           --password-stdin read the password from stdin, not the process arguments\n\
           --encoding      request one encoding plus Raw; exit 3 if not observed within 10 seconds\n\
           --list-encodings print all implemented encoding names, one per line\n\
           -v / -vv        debug / trace logging"
    );
    std::process::exit(2)
}

#[tokio::main]
async fn main() -> Result<std::process::ExitCode> {
    let mut verbose = 0u8;
    let mut positional = Vec::new();
    let mut requested_encoding = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-v" => verbose = verbose.max(1),
            "-vv" => verbose = 2,
            "--encoding" => {
                let name = args.next().context("--encoding requires a name")?;
                requested_encoding = Some(
                    ENCODINGS
                        .iter()
                        .find(|(candidate, _)| *candidate == name)
                        .map(|(_, encoding)| *encoding)
                        .with_context(|| {
                            format!("unknown encoding {name:?}; use --list-encodings")
                        })?,
                );
            }
            "--list-encodings" => {
                for (name, _) in ENCODINGS {
                    println!("{name}");
                }
                return Ok(std::process::ExitCode::SUCCESS);
            }
            _ => positional.push(arg),
        }
    }

    let level = match verbose {
        0 => Level::INFO,
        1 => Level::DEBUG,
        _ => Level::TRACE,
    };
    let observed = DecodedEncodings::default();
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_target(false)
                .with_filter(filter::LevelFilter::from_level(level)),
        )
        .with(observed.clone().with_filter(filter::filter_fn(|metadata| {
            metadata.fields().field("decoded_encoding").is_some()
        })))
        .init();

    let Some(address) = positional.first() else {
        usage();
    };
    let connect = match positional.get(1).map(String::as_str) {
        None if requested_encoding.is_none() => None,
        Some("--connect") if positional.len() == 4 => {
            match (positional.get(2), positional.get(3)) {
                (Some(username), Some(password)) if password == "--password-stdin" => {
                    Some((username.clone(), read_password(std::io::stdin().lock())?))
                }
                (Some(username), Some(password)) => {
                    eprintln!("warning: command-line passwords are visible to other processes; prefer --password-stdin");
                    Some((username.clone(), password.clone()))
                }
                _ => usage(),
            }
        }
        _ => usage(),
    };
    let address = if address.contains(':') {
        address.clone()
    } else {
        format!("{address}:{DEFAULT_PORT}")
    };

    let outcome = match connect {
        Some((username, password)) => {
            connect_with_ard(
                &address,
                &username,
                &password,
                requested_encoding,
                &observed,
                Duration::from_secs(10),
            )
            .await?
        }
        None => {
            probe_security_types(&address).await?;
            ProbeOutcome::Passed
        }
    };
    Ok(match outcome {
        ProbeOutcome::Passed => std::process::ExitCode::SUCCESS,
        ProbeOutcome::NotObserved => std::process::ExitCode::from(3),
    })
}

fn read_password(mut input: impl std::io::BufRead) -> Result<String> {
    let mut password = String::new();
    if input
        .read_line(&mut password)
        .context("cannot read password")?
        == 0
    {
        bail!("no password supplied on stdin");
    }
    if password.ends_with('\n') {
        password.pop();
        if password.ends_with('\r') {
            password.pop();
        }
    }
    Ok(password)
}

fn security_type_name(security_type: u8) -> &'static str {
    match security_type {
        0 => "invalid",
        1 => "None",
        2 => "VNC auth",
        16 => "Tight",
        18 => "TLS",
        19 => "VeNCrypt",
        30 => "Apple ARD",
        33 | 35 => "Apple (legacy SRP/DH)",
        36 => "Apple SRP",
        _ => "unknown",
    }
}

async fn read_failure_reason(stream: &mut TcpStream) -> Result<String> {
    let length = stream.read_u32().await?.min(4096) as usize;
    let mut reason = vec![0u8; length];
    stream.read_exact(&mut reason).await?;
    Ok(String::from_utf8_lossy(&reason).into_owned())
}

async fn probe_security_types(address: &str) -> Result<()> {
    let mut stream = TcpStream::connect(address)
        .await
        .with_context(|| format!("cannot connect to {address}"))?;

    let mut version = [0u8; 12];
    stream.read_exact(&mut version).await?;
    println!("server version: {:?}", String::from_utf8_lossy(&version));
    println!("apple server:   {}", &version == APPLE_VERSION);

    let reply: &[u8; 12] = match &version {
        b"RFB 003.003\n" => b"RFB 003.003\n",
        b"RFB 003.007\n" => b"RFB 003.007\n",
        _ => b"RFB 003.008\n",
    };
    stream.write_all(reply).await?;

    if reply == b"RFB 003.003\n" {
        let security_type = stream.read_u32().await?;
        println!(
            "offered (3.3 single): {security_type} ({})",
            security_type_name(security_type as u8)
        );
        return Ok(());
    }

    let count = stream.read_u8().await?;
    if count == 0 {
        let reason = read_failure_reason(&mut stream).await?;
        bail!("server refused the connection: {reason}");
    }
    let mut types = vec![0u8; count as usize];
    stream.read_exact(&mut types).await?;
    let described = types
        .iter()
        .map(|t| format!("{t} ({})", security_type_name(*t)))
        .collect::<Vec<_>>()
        .join(", ");
    println!("offered security types: {described}");
    if types.contains(&30) {
        println!(
            "=> type 30 (Apple ARD) is available; retry with --connect <username> --password-stdin"
        );
    } else {
        println!("=> type 30 (Apple ARD) is NOT offered by this server");
    }
    Ok(())
}

async fn connect_with_ard(
    address: &str,
    username: &str,
    password: &str,
    requested_encoding: Option<VncEncoding>,
    observed: &DecodedEncodings,
    observation_time: Duration,
) -> Result<ProbeOutcome> {
    let tcp = TcpStream::connect(address)
        .await
        .with_context(|| format!("cannot connect to {address}"))?;
    let started = Instant::now();

    let mut connector = VncConnector::new(tcp)
        .set_ard_credentials(username, password)
        .set_auth_method(async { Err(VncError::NoPassword) })
        .allow_shared(true)
        .set_pixel_format(PixelFormat::bgra());
    let encodings = match requested_encoding {
        Some(VncEncoding::Raw) => vec![VncEncoding::Raw],
        Some(encoding) => vec![encoding, VncEncoding::Raw],
        None => vec![
            VncEncoding::Tight,
            VncEncoding::Zrle,
            VncEncoding::CopyRect,
            VncEncoding::Raw,
        ],
    };
    println!("requesting encodings: {encodings:?}");
    for encoding in encodings {
        connector = connector.add_encoding(encoding);
    }
    let state = connector.build()?.try_start().await;
    let vnc = match state {
        Ok(state) => state.finish()?,
        Err(VncError::ArdNotOffered) => {
            bail!("the server does not offer Apple ARD (type 30); run without --connect to see the offered security types")
        }
        Err(VncError::NoPassword) => {
            bail!("the server does not offer Apple ARD (type 30); it wants VNC authentication instead")
        }
        Err(VncError::WrongPassword) => {
            bail!("ARD authentication failed: credentials rejected")
        }
        Err(e) => return Err(e.into()),
    };
    println!(
        "ARD authentication succeeded in {:?}, desktop name: {:?}",
        started.elapsed(),
        vnc.server_name()
    );

    let mut frame_seen = false;
    let mut next_refresh = Instant::now() + Duration::from_secs(1);
    let first_frame = tokio::time::timeout(observation_time, async {
        loop {
            match vnc.poll_event().await? {
                Some(VncEvent::SetResolution(screen)) => {
                    println!("resolution: {screen:?} ({:?})", started.elapsed());
                }
                Some(VncEvent::RawImage(rect, data)) => {
                    if !frame_seen {
                        println!("first frame: rect {rect:?}, {} bytes", data.len());
                    }
                    frame_seen = true;
                }
                Some(VncEvent::JpegImage(rect, data)) => {
                    if !frame_seen {
                        println!("first frame: rect {rect:?}, {} JPEG bytes", data.len());
                    }
                    frame_seen = true;
                }
                Some(VncEvent::Error(message)) => return Err(VncError::General(message)),
                Some(_) => {}
                None => tokio::time::sleep(Duration::from_millis(5)).await,
            }
            if frame_seen
                && requested_encoding
                    .map(|encoding| observed.contains(encoding))
                    .unwrap_or(true)
            {
                return Ok::<(), VncError>(());
            }
            if requested_encoding.is_some() && Instant::now() >= next_refresh {
                vnc.input(X11Event::Refresh).await?;
                next_refresh = Instant::now() + Duration::from_secs(1);
            }
        }
    })
    .await;

    match first_frame {
        Ok(Ok(())) => {
            println!(
                "success: ARD login and first frame received in {:?}",
                started.elapsed()
            );
            if let Some(encoding) = requested_encoding {
                println!("PASS: processed requested wire encoding {encoding:?}");
            }
            vnc.close().await?;
            Ok(ProbeOutcome::Passed)
        }
        Ok(Err(e)) => {
            let _ = vnc.close().await;
            Err(e.into())
        }
        Err(_) => {
            vnc.close().await?;
            if let Some(encoding) = requested_encoding.filter(|_| frame_seen) {
                println!(
                    "NOT OBSERVED: requested {encoding:?}; processed encodings: {:?}. No unsupported-encoding conclusion can be drawn.",
                    observed.names()
                );
                Ok(ProbeOutcome::NotObserved)
            } else {
                bail!("timed out waiting for the first frame")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    fn encoding_payload(encoding: VncEncoding) -> Vec<u8> {
        match encoding {
            VncEncoding::Raw => vec![1, 2, 3, 255],
            VncEncoding::CopyRect => vec![0; 4],
            VncEncoding::Tight => vec![0x80, 1, 2, 3],
            VncEncoding::Trle => vec![0, 1, 2, 3],
            VncEncoding::Zrle => {
                // A 1x1 raw tile in an ongoing zlib stream, ending with Z_SYNC_FLUSH.
                vec![
                    0, 0, 0, 16, 0x78, 1, 0, 4, 0, 0xfb, 0xff, 0, 1, 2, 3, 0, 0, 0, 0xff, 0xff,
                ]
            }
            VncEncoding::CursorPseudo => vec![1, 2, 3, 255, 0x80],
            VncEncoding::DesktopSizePseudo | VncEncoding::LastRectPseudo => vec![],
            VncEncoding::ExtendedDesktopSizePseudo => {
                let mut payload = vec![1, 0, 0, 0];
                payload.extend(0_u32.to_be_bytes());
                for value in [0_u16, 0, 1, 1] {
                    payload.extend(value.to_be_bytes());
                }
                payload.extend(0_u32.to_be_bytes());
                payload
            }
        }
    }

    #[tokio::test]
    async fn encoding_probe_requires_the_requested_wire_encoding() {
        let observed = DecodedEncodings::default();
        let subscriber = tracing_subscriber::registry().with(observed.clone());
        let _guard = tracing::subscriber::set_default(subscriber);

        let mut cases: Vec<_> = ENCODINGS
            .iter()
            .map(|(_, encoding)| {
                (
                    *encoding,
                    *encoding,
                    encoding_payload(*encoding),
                    Some(ProbeOutcome::Passed),
                )
            })
            .collect();
        cases.extend([
            (
                VncEncoding::Tight,
                VncEncoding::Raw,
                vec![1, 2, 3, 255],
                Some(ProbeOutcome::NotObserved),
            ),
            (VncEncoding::Tight, VncEncoding::Tight, vec![0xa0], None),
        ]);
        for (requested, wire_encoding, payload, expected) in cases {
            observed.0.store(0, Ordering::Relaxed);
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap().to_string();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                stream.write_all(b"RFB 003.008\n").await.unwrap();
                let mut version = [0; 12];
                stream.read_exact(&mut version).await.unwrap();
                assert_eq!(&version, b"RFB 003.008\n");
                stream.write_all(&[1, 1]).await.unwrap();
                assert_eq!(stream.read_u8().await.unwrap(), 1);
                stream.write_u32(0).await.unwrap();
                assert_eq!(stream.read_u8().await.unwrap(), 1);
                stream.write_u16(1).await.unwrap();
                stream.write_u16(1).await.unwrap();
                stream
                    .write_all(&Vec::<u8>::from(PixelFormat::bgra()))
                    .await
                    .unwrap();
                stream.write_u32(4).await.unwrap();
                stream.write_all(b"test").await.unwrap();
                let mut pixel_format = [0; 20];
                stream.read_exact(&mut pixel_format).await.unwrap();
                assert_eq!(pixel_format[0], 0);
                assert_eq!(stream.read_u8().await.unwrap(), 2);
                assert_eq!(stream.read_u8().await.unwrap(), 0);
                let count = if requested == VncEncoding::Raw { 1 } else { 2 };
                assert_eq!(stream.read_u16().await.unwrap(), count);
                assert_eq!(stream.read_u32().await.unwrap(), requested as u32);
                if count == 2 {
                    assert_eq!(stream.read_u32().await.unwrap(), 0);
                }
                let mut refresh = [0; 10];
                stream.read_exact(&mut refresh).await.unwrap();
                assert_eq!(refresh[0], 3);
                let mut rectangles = Vec::new();
                if !matches!(
                    wire_encoding,
                    VncEncoding::Raw | VncEncoding::Tight | VncEncoding::Trle | VncEncoding::Zrle
                ) {
                    rectangles.push((VncEncoding::Raw, encoding_payload(VncEncoding::Raw)));
                }
                rectangles.push((wire_encoding, payload));
                stream.write_all(&[0, 0]).await.unwrap();
                stream.write_u16(rectangles.len() as u16).await.unwrap();
                for (encoding, payload) in rectangles {
                    for value in [0_u16, 0, 1, 1] {
                        stream.write_u16(value).await.unwrap();
                    }
                    stream.write_u32(encoding as u32).await.unwrap();
                    stream.write_all(&payload).await.unwrap();
                }
                assert_eq!(
                    stream.read_u8().await.unwrap_err().kind(),
                    std::io::ErrorKind::UnexpectedEof
                );
            });
            let outcome = connect_with_ard(
                &address,
                "test",
                "test",
                Some(requested),
                &observed,
                Duration::from_secs(1),
            )
            .await;
            match expected {
                Some(expected) => assert_eq!(outcome.unwrap(), expected, "{requested:?}"),
                None => assert!(outcome.is_err(), "{requested:?}"),
            }
            server.await.unwrap();
        }
    }

    #[test]
    fn stdin_password_preserves_spaces_and_only_removes_the_line_ending() {
        for input in [" p ass \n", " p ass \r\n", " p ass "] {
            assert_eq!(read_password(input.as_bytes()).unwrap(), " p ass ");
        }
        assert_eq!(read_password("\n".as_bytes()).unwrap(), "");
        assert!(read_password("".as_bytes()).is_err());
    }
}
