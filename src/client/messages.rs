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
                Ok(Self::ServerCutText(
                    crate::limits::string(reader, crate::limits::MAX_TEXT).await?,
                ))
            }
            _ => Err(VncError::WrongServerMessage),
        }
    }
}

#[cfg(test)]
mod client_msg_tests {
    use super::*;
    use crate::{DesktopLayout, ScreenLayout};

    async fn encode(msg: ClientMsg) -> Vec<u8> {
        let mut out = Vec::new();
        msg.write(&mut out).await.unwrap();
        out
    }

    #[tokio::test]
    async fn set_desktop_size_matches_the_wire_format() {
        // Message 251: type, padding, width, height, screen count, padding, then 16
        // bytes per screen, followed by the one-pixel incremental update request that
        // lets a server release the confirmation.
        let bytes = encode(ClientMsg::SetDesktopSize(DesktopLayout {
            width: 1600,
            height: 833,
            screens: vec![ScreenLayout {
                id: 0x0000_0001,
                x: 0,
                y: 0,
                width: 1600,
                height: 833,
                flags: 0,
            }],
        }))
        .await;

        assert_eq!(
            bytes,
            vec![
                251, // message-type
                0,   // padding
                0x06, 0x40, // width  = 1600
                0x03, 0x41, // height = 833
                1,    // number-of-screens
                0,    // padding
                0x00, 0x00, 0x00, 0x01, // screen id
                0x00, 0x00, // screen x
                0x00, 0x00, // screen y
                0x06, 0x40, // screen width
                0x03, 0x41, // screen height
                0x00, 0x00, 0x00, 0x00, // screen flags
                3, 1, 0, 0, 0, 0, 0, 1, 0, 1, // and the 1x1 incremental request
            ]
        );
    }

    #[tokio::test]
    async fn set_desktop_size_preserves_screen_ids_and_flags() {
        // The id is how a server tells a moved screen from a new one, and unknown
        // flag bits have to survive the round trip.
        let bytes = encode(ClientMsg::SetDesktopSize(DesktopLayout {
            width: 800,
            height: 600,
            screens: vec![
                ScreenLayout {
                    id: 0xdead_beef,
                    x: 0,
                    y: 0,
                    width: 400,
                    height: 600,
                    flags: 0xa5a5_a5a5,
                },
                ScreenLayout {
                    id: 0x0bad_c0de,
                    x: 400,
                    y: 0,
                    width: 400,
                    height: 600,
                    flags: 0,
                },
            ],
        }))
        .await;

        assert_eq!(bytes[6], 2, "screen count");
        assert_eq!(&bytes[8..12], &[0xde, 0xad, 0xbe, 0xef]);
        assert_eq!(&bytes[20..24], &[0xa5, 0xa5, 0xa5, 0xa5]);
        assert_eq!(&bytes[24..28], &[0x0b, 0xad, 0xc0, 0xde]);
    }

    #[tokio::test]
    async fn a_framebuffer_update_request_carries_the_incremental_flag() {
        let rect = Rect {
            x: 0,
            y: 0,
            width: 1600,
            height: 833,
        };
        let incremental = encode(ClientMsg::FramebufferUpdateRequest(rect, 1)).await;
        assert_eq!(incremental[0..2], [3, 1]);
        let full = encode(ClientMsg::FramebufferUpdateRequest(rect, 0)).await;
        assert_eq!(full[0..2], [3, 0]);
        assert_eq!(&full[2..10], &[0, 0, 0, 0, 0x06, 0x40, 0x03, 0x41]);
    }

    #[tokio::test]
    async fn key_and_pointer_events_match_the_spec() {
        let key = encode(ClientMsg::KeyEvent(0xffe1, true)).await;
        assert_eq!(key, vec![4, 1, 0, 0, 0x00, 0x00, 0xff, 0xe1]);
        let up = encode(ClientMsg::KeyEvent(0x61, false)).await;
        assert_eq!(up, vec![4, 0, 0, 0, 0x00, 0x00, 0x00, 0x61]);
        let pointer = encode(ClientMsg::PointerEvent(1599, 832, 0b101)).await;
        assert_eq!(pointer, vec![5, 0b101, 0x06, 0x3f, 0x03, 0x40]);
    }
}

#[cfg(test)]
mod server_msg_tests {
    use super::*;

    /// Parse one message, and hand back whatever is left on the stream.
    ///
    /// The leftovers are half the point: a parser that stops early leaves the next
    /// read starting mid-message, and from there every later message is garbage --
    /// which looks nothing like the bug that caused it.
    async fn read(bytes: &[u8]) -> (Result<ServerMsg, VncError>, Vec<u8>) {
        let mut input = bytes;
        let result = ServerMsg::read(&mut input).await;
        (result, input.to_vec())
    }

    /// A `Bell`, as something recognisable to put after a message under test.
    const NEXT_MESSAGE: [u8; 1] = [2];

    #[tokio::test]
    async fn a_framebuffer_update_carries_its_rectangle_count() {
        let (msg, rest) = read(&[0, 0, 0x01, 0x2c]).await;
        assert!(
            matches!(msg, Ok(ServerMsg::FramebufferUpdate(300))),
            "{msg:?}"
        );
        assert!(rest.is_empty());
    }

    #[tokio::test]
    async fn a_bell_is_just_its_type_byte() {
        let (msg, rest) = read(&[2, 0xff]).await;
        assert!(matches!(msg, Ok(ServerMsg::Bell)), "{msg:?}");
        assert_eq!(rest, vec![0xff], "read past the end of a Bell");
    }

    #[tokio::test]
    async fn an_unknown_message_type_is_refused() {
        // There is no length to skip, so the stream cannot be recovered and saying so
        // is all that is left.
        let (msg, _) = read(&[99]).await;
        assert!(matches!(msg, Err(VncError::WrongServerMessage)), "{msg:?}");
    }

    #[tokio::test]
    async fn cut_text_arrives_as_a_string() {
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
    async fn cut_text_that_is_not_utf8_is_substituted_rather_than_refused() {
        // Losing a character is better than losing the session.
        let mut bytes = vec![3, 0, 0, 0];
        bytes.extend_from_slice(&3u32.to_be_bytes());
        bytes.extend_from_slice(&[0xff, 0xfe, b'a']);

        let (msg, _) = read(&bytes).await;
        match msg {
            Ok(ServerMsg::ServerCutText(text)) => {
                assert!(text.ends_with('a'), "got {text:?}");
                assert!(text.contains('\u{fffd}'), "expected replacements: {text:?}");
            }
            other => panic!("{other:?}"),
        }
    }
}
