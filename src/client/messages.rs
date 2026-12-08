use super::clipboard;
use crate::{PixelFormat, Rect, VncEncoding, VncError};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

#[derive(Debug)]
pub(super) enum ClientMsg {
    SetPixelFormat(PixelFormat),
    SetEncodings(Vec<VncEncoding>),
    FramebufferUpdateRequest(Rect, u8),
    KeyEvent(u32, bool),
    PointerEvent(u16, u16, u8),
    ClientCutText(String),
    /// A `ClientCutText` in the extended form: the body from [`clipboard`], sent
    /// under a negative length. Only legal once the server has answered our
    /// `SetEncodings` with a `caps` message.
    ExtendedCutText(Vec<u8>),
    #[cfg(not(target_arch = "wasm32"))]
    SetDesktopSize(crate::DesktopLayout),
}

impl ClientMsg {
    pub(super) async fn write<S>(self, writer: &mut S) -> Result<(), VncError>
    where
        S: AsyncWrite + Unpin,
    {
        match self {
            ClientMsg::SetPixelFormat(pf) => {
                // +--------------+--------------+--------------+
                // | No. of bytes | Type [Value] | Description  |
                // +--------------+--------------+--------------+
                // | 1            | U8 [0]       | message-type |
                // | 3            |              | padding      |
                // | 16           | PIXEL_FORMAT | pixel-format |
                // +--------------+--------------+--------------+
                let mut payload = vec![0_u8, 0, 0, 0];
                payload.extend(<PixelFormat as Into<Vec<u8>>>::into(pf));
                writer.write_all(&payload).await?;
                Ok(())
            }
            ClientMsg::SetEncodings(encodings) => {
                //  +--------------+--------------+---------------------+
                // | No. of bytes | Type [Value] | Description         |
                // +--------------+--------------+---------------------+
                // | 1            | U8 [2]       | message-type        |
                // | 1            |              | padding             |
                // | 2            | U16          | number-of-encodings |
                // +--------------+--------------+---------------------+

                // This is followed by number-of-encodings repetitions of the following:
                // +--------------+--------------+---------------+
                // | No. of bytes | Type [Value] | Description   |
                // +--------------+--------------+---------------+
                // | 4            | S32          | encoding-type |
                // +--------------+--------------+---------------+
                let mut payload = vec![2, 0];
                payload.extend_from_slice(&(encodings.len() as u16).to_be_bytes());
                for e in encodings {
                    payload.write_u32(e.into()).await?;
                }
                writer.write_all(&payload).await?;
                Ok(())
            }
            ClientMsg::FramebufferUpdateRequest(rect, incremental) => {
                // +--------------+--------------+--------------+
                // | No. of bytes | Type [Value] | Description  |
                // +--------------+--------------+--------------+
                // | 1            | U8 [3]       | message-type |
                // | 1            | U8           | incremental  |
                // | 2            | U16          | x-position   |
                // | 2            | U16          | y-position   |
                // | 2            | U16          | width        |
                // | 2            | U16          | height       |
                // +--------------+--------------+--------------+
                let mut payload = vec![3, incremental];
                payload.extend_from_slice(&rect.x.to_be_bytes());
                payload.extend_from_slice(&rect.y.to_be_bytes());
                payload.extend_from_slice(&rect.width.to_be_bytes());
                payload.extend_from_slice(&rect.height.to_be_bytes());
                writer.write_all(&payload).await?;
                Ok(())
            }
            ClientMsg::KeyEvent(keycode, down) => {
                // +--------------+--------------+--------------+
                // | No. of bytes | Type [Value] | Description  |
                // +--------------+--------------+--------------+
                // | 1            | U8 [4]       | message-type |
                // | 1            | U8           | down-flag    |
                // | 2            |              | padding      |
                // | 4            | U32          | key          |
                // +--------------+--------------+--------------+
                let mut payload = vec![4, down as u8, 0, 0];
                payload.write_u32(keycode).await?;
                writer.write_all(&payload).await?;
                Ok(())
            }
            ClientMsg::PointerEvent(x, y, mask) => {
                // +--------------+--------------+--------------+
                // | No. of bytes | Type [Value] | Description  |
                // +--------------+--------------+--------------+
                // | 1            | U8 [5]       | message-type |
                // | 1            | U8           | button-mask  |
                // | 2            | U16          | x-position   |
                // | 2            | U16          | y-position   |
                // +--------------+--------------+--------------+
                let mut payload = vec![5, mask];
                payload.write_u16(x).await?;
                payload.write_u16(y).await?;
                writer.write_all(&payload).await?;
                Ok(())
            }
            #[cfg(not(target_arch = "wasm32"))]
            ClientMsg::SetDesktopSize(layout) => {
                layout.validate()?;
                let mut payload = vec![251, 0];
                payload.extend_from_slice(&layout.width.to_be_bytes());
                payload.extend_from_slice(&layout.height.to_be_bytes());
                payload.extend_from_slice(&[layout.screens.len() as u8, 0]);
                for screen in layout.screens {
                    payload.extend_from_slice(&screen.id.to_be_bytes());
                    payload.extend_from_slice(&screen.x.to_be_bytes());
                    payload.extend_from_slice(&screen.y.to_be_bytes());
                    payload.extend_from_slice(&screen.width.to_be_bytes());
                    payload.extend_from_slice(&screen.height.to_be_bytes());
                    payload.extend_from_slice(&screen.flags.to_be_bytes());
                }
                // Some servers release resize confirmations only with an outstanding
                // update request. Keep it ordered with the resize and bounded to one pixel.
                payload.extend_from_slice(&[3, 1, 0, 0, 0, 0, 0, 1, 0, 1]);
                writer.write_all(&payload).await?;
                Ok(())
            }
            ClientMsg::ExtendedCutText(body) => {
                // The same message as ClientCutText, with the length negated to say
                // the payload is the extended form rather than Latin-1 text. The
                // magnitude is the whole body including its flags word. Negating a
                // length that does not fit in an `i32` would send a *positive* one
                // and hand the server our zlib stream as if it were text; nothing we
                // build comes close, so this is a guard, not a case to handle.
                let len = i32::try_from(body.len()).map_err(|_| {
                    VncError::General(format!("extended clipboard body of {} bytes", body.len()))
                })?;
                let mut payload = vec![6_u8, 0, 0, 0];
                payload.write_i32(-len).await?;
                payload.write_all(&body).await?;
                writer.write_all(&payload).await?;
                Ok(())
            }
            ClientMsg::ClientCutText(s) => {
                //   +--------------+--------------+--------------+
                //   | No. of bytes | Type [Value] | Description  |
                //   +--------------+--------------+--------------+
                //   | 1            | U8 [6]       | message-type |
                //   | 3            |              | padding      |
                //   | 4            | U32          | length       |
                //   | length       | U8 array     | text         |
                //   +--------------+--------------+--------------+
                let mut payload = vec![6_u8, 0, 0, 0];
                payload.write_u32(s.len() as u32).await?;
                payload.write_all(s.as_bytes()).await?;
                writer.write_all(&payload).await?;
                Ok(())
            }
        }
    }
}

#[derive(Debug)]
pub(super) enum ServerMsg {
    FramebufferUpdate(u16),
    // SetColorMapEntries,
    Bell,
    ServerCutText(String),
    /// A `ServerCutText` in the extended form, marked by a negative length.
    ExtendedClipboard(clipboard::Message),
}

impl ServerMsg {
    pub(super) async fn read<S>(reader: &mut S) -> Result<Self, VncError>
    where
        S: AsyncRead + Unpin,
    {
        let server_msg = reader.read_u8().await?;

        match server_msg {
            0 => {
                // FramebufferUpdate
                //   +--------------+--------------+----------------------+
                //   | No. of bytes | Type [Value] | Description          |
                //   +--------------+--------------+----------------------+
                //   | 1            | U8 [0]       | message-type         |
                //   | 1            |              | padding              |
                //   | 2            | U16          | number-of-rectangles |
                //   +--------------+--------------+----------------------+
                let _padding = reader.read_u8().await?;
                let rects = reader.read_u16().await?;
                Ok(ServerMsg::FramebufferUpdate(rects))
            }
            1 => {
                // SetColorMapEntries
                // +--------------+--------------+------------------+
                // | No. of bytes | Type [Value] | Description      |
                // +--------------+--------------+------------------+
                // | 1            | U8 [1]       | message-type     |
                // | 1            |              | padding          |
                // | 2            | U16          | first-color      |
                // | 2            | U16          | number-of-colors |
                // +--------------+--------------+------------------+
                Err(VncError::WrongServerMessage)
            }
            2 => {
                // Bell
                //   +--------------+--------------+--------------+
                //   | No. of bytes | Type [Value] | Description  |
                //   +--------------+--------------+--------------+
                //   | 1            | U8 [2]       | message-type |
                //   +--------------+--------------+--------------+
                Ok(ServerMsg::Bell)
            }
            3 => {
                // ServerCutText
                // +--------------+--------------+--------------+
                // | No. of bytes | Type [Value] | Description  |
                // +--------------+--------------+--------------+
                // | 1            | U8 [3]       | message-type |
                // | 3            |              | padding      |
                // | 4            | U32          | length       |
                // | length       | U8 array     | text         |
                // +--------------+--------------+--------------+
                let mut padding = [0; 3];
                reader.read_exact(&mut padding).await?;
                // The length is *signed*: a negative one means the extended clipboard
                // extension, whose payload is a different shape entirely, and whose
                // magnitude is the byte count. Read as unsigned, -8 becomes four
                // billion and the client spends the rest of the session trying to
                // skip that many bytes.
                let len = reader.read_i32().await?;
                if len < 0 {
                    return read_extended_clipboard(reader, len.unsigned_abs() as usize).await;
                }
                let len = len as usize;
                if len > crate::limits::MAX_TEXT {
                    return Err(VncError::General("VNC string exceeds size limit".into()));
                }
                let mut text = vec![0; len];
                reader.read_exact(&mut text).await?;
                Ok(Self::ServerCutText(
                    String::from_utf8_lossy(&text).into_owned(),
                ))
            }
            _ => Err(VncError::WrongServerMessage),
        }
    }
}

/// Read and throw away `count` bytes, to stay aligned with the stream.
async fn discard<S>(reader: &mut S, mut count: usize) -> Result<(), VncError>
where
    S: AsyncRead + Unpin,
{
    let mut sink = [0u8; 4096];
    while count > 0 {
        let n = count.min(sink.len());
        reader.read_exact(&mut sink[..n]).await?;
        count -= n;
    }
    Ok(())
}

/// Read the body of an extended `ServerCutText`, whose length arrived negative.
///
/// `len` is that length's magnitude: the whole body, flags word included.
async fn read_extended_clipboard<S>(reader: &mut S, len: usize) -> Result<ServerMsg, VncError>
where
    S: AsyncRead + Unpin,
{
    if len < 4 {
        return Err(VncError::General(format!(
            "server declared a {len}-byte extended clipboard message, which cannot \
             hold its own flags"
        )));
    }
    if len > crate::limits::MAX_COMPRESSED {
        // Skipping this would mean reading tens of megabytes to find the next message
        // boundary, so refusing is the kinder answer.
        return Err(VncError::General(format!(
            "server declared a {len}-byte extended clipboard payload"
        )));
    }
    // Read it whole -- the length is bounded above and the flags cannot be understood
    // in pieces -- but do not let a length past the cap turn into an allocation.
    let keep = len.min(crate::limits::MAX_TEXT);
    let mut body = vec![0; keep];
    reader.read_exact(&mut body).await?;
    discard(reader, len - keep).await?;
    if len > keep {
        // A clipboard this large is not one a client can do much with, and the
        // truncated remainder would decode as a corrupt zlib stream. The stream is
        // aligned again, so the session continues.
        tracing::warn!("dropping a {len}-byte remote clipboard");
        return Ok(ServerMsg::ExtendedClipboard(clipboard::Message::Ignored));
    }
    Ok(ServerMsg::ExtendedClipboard(clipboard::decode(&body)?))
}

#[cfg(test)]
mod extended_clipboard_tests {
    use super::*;

    /// Parse one message, and hand back whatever is left on the stream: the
    /// contract is that the whole message is consumed even when it is refused.
    async fn read(bytes: &[u8]) -> (Result<ServerMsg, VncError>, Vec<u8>) {
        let mut input = bytes;
        let result = ServerMsg::read(&mut input).await;
        (result, input.to_vec())
    }

    /// A `Bell`, as something recognisable to put after the message under test.
    const NEXT_MESSAGE: [u8; 1] = [2];

    #[tokio::test]
    async fn a_negative_cut_text_length_is_the_extension_not_four_billion_bytes() {
        let body = clipboard::notify();
        let mut bytes = vec![3, 0, 0, 0];
        bytes.extend_from_slice(&(-(body.len() as i32)).to_be_bytes());
        bytes.extend_from_slice(&body);
        bytes.extend_from_slice(&NEXT_MESSAGE);

        let (msg, rest) = read(&bytes).await;
        match msg {
            Ok(ServerMsg::ExtendedClipboard(clipboard::Message::Notify { text })) => assert!(text),
            other => panic!("{other:?}"),
        }
        // The length is what found the next message, so the stream is still aligned.
        assert_eq!(rest, NEXT_MESSAGE.to_vec());
    }

    #[tokio::test]
    async fn a_legacy_cut_text_still_arrives_as_before() {
        let mut bytes = vec![3, 0, 0, 0];
        bytes.extend_from_slice(&5u32.to_be_bytes());
        bytes.extend_from_slice(b"hello");
        bytes.extend_from_slice(&NEXT_MESSAGE);

        let (msg, rest) = read(&bytes).await;
        match msg {
            Ok(ServerMsg::ServerCutText(text)) => assert_eq!(text, "hello"),
            other => panic!("{other:?}"),
        }
        assert_eq!(rest, NEXT_MESSAGE.to_vec());
    }

    #[tokio::test]
    async fn an_extended_message_too_short_for_its_flags_is_refused() {
        // Four bytes of flags is the minimum any of these can be.
        let mut bytes = vec![3, 0, 0, 0];
        bytes.extend_from_slice(&(-3i32).to_be_bytes());
        bytes.extend_from_slice(&[0, 0, 0]);

        let (msg, _) = read(&bytes).await;
        match msg {
            Err(VncError::General(text)) => assert!(text.contains("flags"), "{text}"),
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn an_extended_message_past_the_text_cap_is_dropped_but_still_consumed() {
        // Too large to be a clipboard, and the part we would keep is half a zlib
        // stream. Drop it, but read all of it: the session survives a clipboard it
        // cannot hold.
        let len = crate::limits::MAX_TEXT + 32;
        let mut bytes = vec![3, 0, 0, 0];
        bytes.extend_from_slice(&(-(len as i32)).to_be_bytes());
        bytes.extend_from_slice(&vec![0x11; len]);
        bytes.extend_from_slice(&NEXT_MESSAGE);

        let (msg, rest) = read(&bytes).await;
        assert!(matches!(
            msg,
            Ok(ServerMsg::ExtendedClipboard(clipboard::Message::Ignored))
        ));
        assert_eq!(rest, NEXT_MESSAGE.to_vec());
    }

    #[tokio::test]
    async fn an_extended_cut_text_goes_out_under_a_negative_length() {
        // Same message type as the Latin-1 form; the sign of the length is the only
        // thing telling the server which one it is reading.
        let mut out = Vec::new();
        ClientMsg::ExtendedCutText(vec![1, 2, 3, 4, 5])
            .write(&mut out)
            .await
            .unwrap();
        assert_eq!(out[..4], [6, 0, 0, 0]);
        assert_eq!(i32::from_be_bytes(out[4..8].try_into().unwrap()), -5);
        assert_eq!(out[8..], [1, 2, 3, 4, 5]);
    }
}
