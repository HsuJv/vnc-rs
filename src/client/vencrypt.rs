//! VeNCrypt (RFB security type 19) client negotiation.
//!
//! After the client selects security type 19 the VeNCrypt 0.2 handshake runs
//! ([rfbproto], [VeNCrypt]):
//!
//! 1. Server: two `U8`, the highest VeNCrypt version it supports.
//! 2. Client: two `U8`, the version to use. Only 0.2 is implemented.
//! 3. Server: one `U8`, `0` when the version is accepted.
//! 4. Server: one `U8` sub-type count `n`, then `n` `U32` sub-types.
//! 5. Client: one `U32`, the chosen sub-type.
//! 6. For an X509 sub-type the server acknowledges with one `U8` (`1` = go on)
//!    and the TLS handshake starts. The bare `Plain` sub-type has no
//!    acknowledgement and stays in plain text.
//! 7. The sub-type's inner authentication runs (none, VNC authentication or
//!    username/password), followed by the usual `SecurityResult`.
//!
//! The X509 sub-types (260 to 262) are supported. The anonymous-TLS sub-types
//! (257 to 259) need anonymous Diffie-Hellman cipher suites, which rustls does
//! not implement, so they are never chosen. The plain-text `Plain` sub-type
//! (256) sends the password unencrypted and is only chosen when the caller
//! allows it with [`VencryptConfig::allow_plaintext`].
//!
//! [rfbproto]: https://github.com/rfbproto/rfbproto/blob/master/rfbproto.rst#vencrypt
//! [VeNCrypt]: https://www.berrange.com/~dan/vencrypt.txt

use std::sync::Arc;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::ClientConfig;
use tokio_rustls::TlsConnector;

use super::auth::{AuthHelper, AuthResult};
use super::connection::VncClient;
use crate::{PixelFormat, VncEncoding, VncError, VncVersion};

const PLAIN: u32 = 256;
const TLS_NONE: u32 = 257;
const TLS_VNC: u32 = 258;
const TLS_PLAIN: u32 = 259;
const X509_NONE: u32 = 260;
const X509_VNC: u32 = 261;
const X509_PLAIN: u32 = 262;

/// Client settings for the VeNCrypt security type.
///
/// The TLS client configuration is supplied by the caller, so the caller
/// decides the crypto provider and how the server certificate is verified
/// (web PKI roots, a private CA, a pinned certificate, ...).
///
/// The password for the VNC-authentication and username/password sub-types
/// comes from the connector's
/// [`set_auth_method`](super::VncConnector::set_auth_method) callback.
#[derive(Clone)]
pub struct VencryptConfig {
    tls: Arc<ClientConfig>,
    server_name: ServerName<'static>,
    username: Option<String>,
    allow_plaintext: bool,
}

impl VencryptConfig {
    /// Use `tls` for the X509 sub-types and verify the server certificate
    /// against `server_name` (usually the host name that was dialled).
    pub fn new(tls: Arc<ClientConfig>, server_name: ServerName<'static>) -> Self {
        Self {
            tls,
            server_name,
            username: None,
            allow_plaintext: false,
        }
    }

    /// Username for the username/password sub-types (`X509Plain`, `Plain`).
    ///
    /// With a username the username/password sub-types are preferred,
    /// without one the VNC-authentication ones.
    pub fn username(mut self, username: impl Into<String>) -> Self {
        self.username = Some(username.into());
        self
    }

    /// Allow the `Plain` sub-type (256), which sends the username and the
    /// password **without encryption**. Off by default; even when allowed it
    /// is only chosen if the server offers no X509 sub-type.
    pub fn allow_plaintext(mut self, allow: bool) -> Self {
        self.allow_plaintext = allow;
        self
    }
}

impl std::fmt::Debug for VencryptConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VencryptConfig")
            .field("server_name", &self.server_name)
            .field("username", &self.username)
            .field("allow_plaintext", &self.allow_plaintext)
            .finish_non_exhaustive()
    }
}

/// The inner authentication a sub-type runs once its transport is set up.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SubAuth {
    None,
    VncAuth,
    Plain,
}

fn sub_auth(subtype: u32) -> SubAuth {
    match subtype {
        PLAIN | TLS_PLAIN | X509_PLAIN => SubAuth::Plain,
        TLS_VNC | X509_VNC => SubAuth::VncAuth,
        TLS_NONE | X509_NONE => SubAuth::None,
        // `select_subtype` never chooses anything else.
        _ => SubAuth::None,
    }
}

/// Pick the preferred sub-type this client can complete, or `None`.
fn select_subtype(offered: &[u32], have_username: bool, allow_plaintext: bool) -> Option<u32> {
    let x509: &[u32] = if have_username {
        &[X509_PLAIN, X509_VNC, X509_NONE]
    } else {
        &[X509_VNC, X509_PLAIN, X509_NONE]
    };
    x509.iter()
        .copied()
        .find(|t| offered.contains(t))
        .or_else(|| (allow_plaintext && offered.contains(&PLAIN)).then_some(PLAIN))
}

/// Run the VeNCrypt handshake and return the connected client.
///
/// Security type 19 has already been selected; `stream` is positioned at the
/// server's VeNCrypt version.
pub(super) async fn connect<S>(
    mut stream: S,
    config: &VencryptConfig,
    password: Option<String>,
    rfb_version: VncVersion,
    init: ClientInit,
) -> Result<VncClient, VncError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let major = stream.read_u8().await?;
    let minor = stream.read_u8().await?;
    if major != 0 || minor < 2 {
        return Err(VncError::Vencrypt(format!(
            "unsupported VeNCrypt version {major}.{minor}, this client requires 0.2"
        )));
    }
    stream.write_all(&[0, 2]).await?;
    stream.flush().await?;
    if stream.read_u8().await? != 0 {
        return Err(VncError::Vencrypt(
            "server rejected VeNCrypt version 0.2".to_owned(),
        ));
    }

    let count = stream.read_u8().await?;
    let mut offered = Vec::with_capacity(count.into());
    for _ in 0..count {
        offered.push(stream.read_u32().await?);
    }
    tracing::trace!("VeNCrypt sub-types offered: {:?}", offered);

    let Some(chosen) = select_subtype(&offered, config.username.is_some(), config.allow_plaintext)
    else {
        // A zero sub-type tells the server that the client gives up.
        let _ = stream.write_u32(0).await;
        let _ = stream.flush().await;
        return Err(VncError::Vencrypt(format!(
            "no supported VeNCrypt sub-type offered: {offered:?}"
        )));
    };
    stream.write_u32(chosen).await?;
    stream.flush().await?;

    let sub = sub_auth(chosen);
    if chosen == PLAIN {
        return finish(stream, sub, config, password, rfb_version, init).await;
    }

    // The acknowledgement comes before the TLS handshake. Leaving it unread
    // would make rustls parse it as the first byte of a TLS record.
    if stream.read_u8().await? == 0 {
        return Err(VncError::Vencrypt(
            "server rejected the chosen VeNCrypt sub-type".to_owned(),
        ));
    }
    let tls = TlsConnector::from(config.tls.clone())
        .connect(config.server_name.clone(), stream)
        .await
        .map_err(|e| VncError::Tls(e.to_string()))?;
    finish(tls, sub, config, password, rfb_version, init).await
}

/// What the client sends and asks for once it is authenticated.
pub(super) struct ClientInit {
    pub(super) shared: bool,
    pub(super) pixel_format: Option<PixelFormat>,
    pub(super) encodings: Vec<VncEncoding>,
}

async fn finish<S>(
    mut stream: S,
    sub: SubAuth,
    config: &VencryptConfig,
    password: Option<String>,
    rfb_version: VncVersion,
    init: ClientInit,
) -> Result<VncClient, VncError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    match sub {
        SubAuth::None => {}
        SubAuth::VncAuth => {
            let password = password.ok_or(VncError::NoPassword)?;
            let auth = AuthHelper::read(&mut stream, &password).await?;
            auth.write(&mut stream).await?;
        }
        SubAuth::Plain => {
            let password = password.ok_or(VncError::NoPassword)?;
            let user = config.username.as_deref().unwrap_or_default().as_bytes();
            let pass = password.as_bytes();
            let length = |bytes: &[u8]| {
                u32::try_from(bytes.len())
                    .map_err(|_| VncError::Vencrypt("credential too long".to_owned()))
            };
            stream.write_u32(length(user)?).await?;
            stream.write_u32(length(pass)?).await?;
            stream.write_all(user).await?;
            stream.write_all(pass).await?;
        }
    }
    stream.flush().await?;

    let result: AuthResult = stream.read_u32().await?.try_into()?;
    if let AuthResult::Failed = result {
        if rfb_version == VncVersion::RFB38 {
            let reason = crate::limits::string(&mut stream, crate::limits::MAX_NAME).await?;
            return Err(VncError::General(reason));
        }
        return Err(VncError::WrongPassword);
    }
    VncClient::new(stream, init.shared, init.pixel_format, init.encodings).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_subtype_maps_to_its_inner_authentication() {
        assert_eq!(sub_auth(PLAIN), SubAuth::Plain);
        assert_eq!(sub_auth(TLS_PLAIN), SubAuth::Plain);
        assert_eq!(sub_auth(X509_PLAIN), SubAuth::Plain);
        assert_eq!(sub_auth(TLS_VNC), SubAuth::VncAuth);
        assert_eq!(sub_auth(X509_VNC), SubAuth::VncAuth);
        assert_eq!(sub_auth(TLS_NONE), SubAuth::None);
        assert_eq!(sub_auth(X509_NONE), SubAuth::None);
    }

    #[test]
    fn selection_follows_the_username() {
        let offered = [X509_NONE, X509_VNC, X509_PLAIN];
        assert_eq!(select_subtype(&offered, false, false), Some(X509_VNC));
        assert_eq!(select_subtype(&offered, true, false), Some(X509_PLAIN));
        assert_eq!(select_subtype(&[X509_NONE], true, false), Some(X509_NONE));
    }

    #[test]
    fn anonymous_tls_is_never_selected() {
        let offered = [TLS_NONE, TLS_VNC, TLS_PLAIN];
        assert_eq!(select_subtype(&offered, false, true), None);
        assert_eq!(select_subtype(&offered, true, true), None);
    }

    #[test]
    fn plaintext_needs_an_explicit_opt_in() {
        assert_eq!(select_subtype(&[PLAIN], true, false), None);
        assert_eq!(select_subtype(&[PLAIN], true, true), Some(PLAIN));
        // X509 still wins over plain text when both are offered.
        assert_eq!(
            select_subtype(&[PLAIN, X509_VNC], false, true),
            Some(X509_VNC)
        );
    }

    #[test]
    fn nothing_known_selects_nothing() {
        assert_eq!(select_subtype(&[], false, true), None);
        assert_eq!(select_subtype(&[999, 1000], true, true), None);
    }
}
