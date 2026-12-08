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
    EnableContinuousUpdates {
        enable: bool,
        rect: Rect,
    },
    Fence {
        flags: u32,
        payload: Vec<u8>,
    },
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
            ClientMsg::EnableContinuousUpdates { enable, rect } => {
                // +--------------+--------------+--------------+
                // | 1            | U8 [150]     | message-type |
                // | 1            | U8           | enable-flag  |
                // | 2            | U16          | x-position   |
                // | 2            | U16          | y-position   |
                // | 2            | U16          | width        |
                // | 2            | U16          | height       |
                // +--------------+--------------+--------------+
                let mut payload = vec![150_u8, enable as u8];
                payload.extend_from_slice(&rect.x.to_be_bytes());
                payload.extend_from_slice(&rect.y.to_be_bytes());
                payload.extend_from_slice(&rect.width.to_be_bytes());
                payload.extend_from_slice(&rect.height.to_be_bytes());
                writer.write_all(&payload).await?;
                Ok(())
            }
            ClientMsg::Fence {
                flags,
                payload: body,
            } => {
                // +--------------+--------------+--------------+
                // | 1            | U8 [248]     | message-type |
                // | 3            |              | padding      |
                // | 4            | U32          | flags        |
                // | 1            | U8           | length       |
                // | length       | U8 array     | payload      |
                // +--------------+--------------+--------------+
                //
                // The payload is capped at 64 bytes by the protocol, and echoing more
                // than we were sent would be a protocol error of our own making.
                let body = if body.len() > 64 {
                    &body[..64]
                } else {
                    &body[..]
                };
                let mut payload = vec![248_u8, 0, 0, 0];
                payload.extend_from_slice(&flags.to_be_bytes());
                payload.push(body.len() as u8);
                payload.extend_from_slice(body);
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
    /// The server has stopped pushing updates. Also its way of saying the extension
    /// exists, the first time it arrives.
    EndOfContinuousUpdates,
    ServerFence {
        flags: u32,
        payload: Vec<u8>,
    },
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
            150 => {
                // EndOfContinuousUpdates carries nothing but its type.
                Ok(ServerMsg::EndOfContinuousUpdates)
            }
            248 => {
                // ServerFence: padding, flags, length, payload.
                let mut padding = [0; 3];
                reader.read_exact(&mut padding).await?;
                let flags = reader.read_u32().await?;
                let len = reader.read_u8().await? as usize;
                // The protocol caps this at 64. A longer one is a broken server, and
                // reading it anyway keeps the stream aligned.
                let mut payload = vec![0; len];
                reader.read_exact(&mut payload).await?;
                if len > 64 {
                    payload.truncate(64);
                }
                Ok(ServerMsg::ServerFence { flags, payload })
            }
            _ => Err(VncError::WrongServerMessage),
        }
    }
}

#[cfg(test)]
mod continuous_updates_tests {
    use super::*;

    async fn encode(msg: ClientMsg) -> Vec<u8> {
        let mut out = Vec::new();
        msg.write(&mut out).await.unwrap();
        out
    }

    /// Parse one message, and hand back whatever is left on the stream: the
    /// contract is that the whole message is consumed even when it is clipped.
    async fn read(bytes: &[u8]) -> (Result<ServerMsg, VncError>, Vec<u8>) {
        let mut input = bytes;
        let result = ServerMsg::read(&mut input).await;
        (result, input.to_vec())
    }

    /// A `Bell`, as something recognisable to put after the message under test.
    const NEXT_MESSAGE: [u8; 1] = [2];

    #[tokio::test]
    async fn enable_continuous_updates_matches_the_wire_format() {
        let bytes = encode(ClientMsg::EnableContinuousUpdates {
            enable: true,
            rect: Rect {
                x: 0,
                y: 0,
                width: 1600,
                height: 832,
            },
        })
        .await;
        assert_eq!(bytes, vec![150, 1, 0, 0, 0, 0, 0x06, 0x40, 0x03, 0x40]);

        let off = encode(ClientMsg::EnableContinuousUpdates {
            enable: false,
            rect: Rect {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
            },
        })
        .await;
        assert_eq!(off[1], 0, "the enable flag has to clear");
    }

    #[tokio::test]
    async fn a_fence_matches_the_wire_format_and_clips_its_payload() {
        let bytes = encode(ClientMsg::Fence {
            flags: 0b11,
            payload: b"sync".to_vec(),
        })
        .await;
        assert_eq!(
            bytes,
            vec![248, 0, 0, 0, 0, 0, 0, 3, 4, b's', b'y', b'n', b'c']
        );

        // The protocol caps a fence payload at 64 bytes; echoing more than that back
        // would be a protocol error of our own making.
        let bytes = encode(ClientMsg::Fence {
            flags: 0,
            payload: vec![0xab; 200],
        })
        .await;
        assert_eq!(bytes[8], 64, "declared length");
        assert_eq!(bytes.len(), 9 + 64);
    }

    #[tokio::test]
    async fn end_of_continuous_updates_is_just_its_type_byte() {
        let (msg, rest) = read(&[150, 0xff]).await;
        assert!(
            matches!(msg, Ok(ServerMsg::EndOfContinuousUpdates)),
            "{msg:?}"
        );
        assert_eq!(rest, vec![0xff]);
    }

    #[tokio::test]
    async fn a_server_fence_carries_its_flags_and_payload() {
        let mut bytes = vec![248, 0, 0, 0];
        bytes.extend_from_slice(&0x8000_0003u32.to_be_bytes());
        bytes.push(4);
        bytes.extend_from_slice(b"hail");
        bytes.extend_from_slice(&NEXT_MESSAGE);

        let (msg, rest) = read(&bytes).await;
        match msg {
            Ok(ServerMsg::ServerFence { flags, payload }) => {
                assert_eq!(flags, 0x8000_0003);
                assert_eq!(payload, b"hail");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(rest, NEXT_MESSAGE.to_vec());
    }

    #[tokio::test]
    async fn an_oversized_fence_payload_is_clipped_but_still_consumed() {
        // A server sending more than 64 bytes is broken, but the bytes are on the
        // stream either way and have to come off it.
        let mut bytes = vec![248, 0, 0, 0];
        bytes.extend_from_slice(&0u32.to_be_bytes());
        bytes.push(200);
        bytes.extend(std::iter::repeat(b'z').take(200));
        bytes.extend_from_slice(&NEXT_MESSAGE);

        let (msg, rest) = read(&bytes).await;
        match msg {
            Ok(ServerMsg::ServerFence { payload, .. }) => assert_eq!(payload.len(), 64),
            other => panic!("{other:?}"),
        }
        assert_eq!(rest, NEXT_MESSAGE.to_vec());
    }

    #[tokio::test]
    async fn a_truncated_fence_is_an_error() {
        // Four bytes of payload promised and one supplied: a connection dropped
        // mid-message.
        let mut bytes = vec![248, 0, 0, 0];
        bytes.extend_from_slice(&0u32.to_be_bytes());
        bytes.push(4);
        bytes.push(b'x');

        let (msg, _) = read(&bytes).await;
        assert!(matches!(msg, Err(VncError::IoError(_))), "{msg:?}");
    }
}
