use super::*;
use crate::{PixelFormat, Rect, VncError, VncEvent};
use std::sync::Mutex;

#[tokio::test]
async fn tight_fill_copy_and_palette_modes_preserve_pixels() {
    let rect = Rect {
        x: 0,
        y: 0,
        width: 2,
        height: 1,
    };
    for (bytes, expected) in [
        (vec![0x80, 1, 2, 3], vec![1, 2, 3, 255, 1, 2, 3, 255]),
        (vec![0, 1, 2, 3, 4, 5, 6], vec![1, 2, 3, 255, 4, 5, 6, 255]),
        (
            vec![0x40, 1, 1, 1, 2, 3, 4, 5, 6, 0x40],
            vec![1, 2, 3, 255, 4, 5, 6, 255],
        ),
        (
            vec![0x40, 1, 2, 1, 2, 3, 4, 5, 6, 7, 8, 9, 0, 2],
            vec![1, 2, 3, 255, 7, 8, 9, 255],
        ),
    ] {
        let output = Mutex::new(Vec::new());
        TightDecoder::new()
            .decode(
                &PixelFormat::rgba(),
                &rect,
                &mut bytes.as_slice(),
                &|event| {
                    output.lock().unwrap().push(event);
                    async { Ok(()) }
                },
            )
            .await
            .unwrap();
        assert!(
            matches!(&output.into_inner().unwrap()[0], VncEvent::RawImage(_, pixels) if pixels == &expected)
        );
    }
}

#[tokio::test]
async fn tight_rejects_invalid_palette_indexes_and_unsupported_formats() {
    let rect = Rect {
        x: 0,
        y: 0,
        width: 2,
        height: 1,
    };
    for bytes in [
        vec![0x40, 1, 0], // a single color must use Fill
        vec![0x40, 1, 2, 1, 2, 3, 4, 5, 6, 7, 8, 9, 3, 0],
    ] {
        let result = TightDecoder::new()
            .decode(
                &PixelFormat::rgba(),
                &rect,
                &mut bytes.as_slice(),
                &|_| async { Ok(()) },
            )
            .await;
        assert!(matches!(result, Err(VncError::InvalidImageData)));
    }
    let mut format = PixelFormat::rgba();
    format.true_color_flag = 0;
    format.red_shift = 255; // ignored for indexed color, must never be shifted
    let result = TightDecoder::new()
        .decode(&format, &rect, &mut &[][..], &|_| async { Ok(()) })
        .await;
    assert!(matches!(result, Err(VncError::WrongPixelFormat)));
}

#[tokio::test]
async fn cursor_preserves_alpha_mask_and_accepts_empty_shapes() {
    for (width, bytes, expected) in [
        (1, vec![1, 2, 3, 0, 0x80], vec![1, 2, 3, 255]),
        (1, vec![1, 2, 3, 255, 0], vec![1, 2, 3, 0]),
        (0, vec![], vec![]),
    ] {
        let output = Mutex::new(Vec::new());
        CursorDecoder::new()
            .decode(
                &PixelFormat::rgba(),
                &Rect {
                    x: 0,
                    y: 0,
                    width,
                    height: 1,
                },
                &mut bytes.as_slice(),
                &|event| {
                    output.lock().unwrap().push(event);
                    async { Ok(()) }
                },
            )
            .await
            .unwrap();
        assert!(
            matches!(&output.into_inner().unwrap()[0], VncEvent::SetCursor(_, pixels) if pixels == &expected)
        );
    }
}

#[tokio::test]
async fn tight_rejects_component_widths_its_filters_cannot_decode() {
    let mut format = PixelFormat::rgba();
    format.red_max = 65535;
    format.red_shift = 0;
    format.green_max = 127;
    format.green_shift = 16;
    format.blue_max = 1;
    format.blue_shift = 23;
    assert!(format.validate().is_ok());
    let result = TightDecoder::new()
        .decode(
            &format,
            &Rect {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
            },
            &mut &[0x40, 2, 255, 255, 255][..],
            &|_| async { Ok(()) },
        )
        .await;
    assert!(matches!(result, Err(VncError::WrongPixelFormat)));
}

// The decoders against rectangles built byte by byte, in the format a native client
// negotiates (BGRA), with the rectangle offsets and the leftovers on the stream asserted.

mod tight {
    use crate::codec::testing::{bgra, bgra_repeated, deflate, format, rect, tight_len, Sink};
    use crate::codec::TightDecoder as Decoder;
    use crate::{VncError, VncEvent};

    /// The control byte: the low nibble resets zlib streams, the high nibble picks the
    /// compression. Written out here because every test below starts with one and the
    /// two halves are easy to transpose.
    fn ctrl(compression: u8, resets: u8) -> u8 {
        (compression << 4) | resets
    }

    const FILL: u8 = 8;
    const JPEG: u8 = 9;
    const PNG: u8 = 10;
    /// Basic compression, stream 0, with an explicit filter byte following (bit 2).
    const BASIC_FILTERED: u8 = 4;
    /// Basic compression, stream 0, filter implied to be `copy`.
    const BASIC_COPY: u8 = 0;

    /// Successive chunks compressed through one stream, as a server does across the
    /// rectangles of a session. Each is sync-flushed, never finished.
    fn deflate_stream(chunks: &[&[u8]]) -> Vec<Vec<u8>> {
        let mut compress = flate2::Compress::new(flate2::Compression::default(), true);
        chunks
            .iter()
            .map(|chunk| {
                let mut out = Vec::with_capacity(chunk.len() + 128);
                compress
                    .compress_vec(chunk, &mut out, flate2::FlushCompress::Sync)
                    .expect("compressing test data");
                out
            })
            .collect()
    }

    async fn decode(bytes: &[u8], width: u16, height: u16) -> Result<Sink, VncError> {
        let sink = Sink::default();
        let mut input = bytes;
        Decoder::new()
            .decode(
                &format(),
                &rect(width, height),
                &mut input,
                &sink.collector(),
            )
            .await?;
        Ok(sink)
    }

    // ------------------------------------------------------------------ fill

    #[tokio::test]
    async fn a_fill_rectangle_is_one_colour_everywhere() {
        // Three bytes of colour stand for the whole rectangle: the cheapest thing
        // Tight can send, and what a flat desktop background arrives as.
        let sink = decode(&[ctrl(FILL, 0), 10, 20, 30], 2, 3).await.unwrap();

        let (got, pixels) = sink.image();
        assert_eq!((got.width, got.height), (2, 3));
        assert_eq!(pixels, bgra_repeated(10, 20, 30, 6));
    }

    // ------------------------------------------------------------------ jpeg

    #[tokio::test]
    async fn a_jpeg_rectangle_is_handed_on_whole() {
        // The Tight decoder does not decode JPEG itself; it hands the payload to the
        // caller, so what matters is that the length prefix is read exactly right and
        // no byte is added or dropped.
        let payload: Vec<u8> = (0..40u8).collect();
        let mut bytes = vec![ctrl(JPEG, 0)];
        bytes.extend(tight_len(payload.len()));
        bytes.extend_from_slice(&payload);

        let sink = decode(&bytes, 4, 4).await.unwrap();

        match sink.events().as_slice() {
            [VncEvent::JpegImage(got, data)] => {
                assert_eq!((got.width, got.height), (4, 4));
                assert_eq!(*data, payload);
            }
            other => panic!("expected one JpegImage, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn the_compact_length_is_read_in_all_three_widths() {
        // Tight writes a length as 7 bits per byte, low group first, the top bit
        // meaning "another follows". One byte up to 127, two to 16383, three beyond --
        // and getting the third wrong desynchronises every later rectangle rather than
        // failing here.
        for len in [1usize, 127, 128, 200, 16383, 16384, 20000] {
            let payload = vec![0xab; len];
            let mut bytes = vec![ctrl(JPEG, 0)];
            bytes.extend(tight_len(len));
            bytes.extend_from_slice(&payload);
            // A trailing byte that must still be on the stream afterwards.
            bytes.push(0xff);

            let sink = Sink::default();
            let mut input = &bytes[..];
            Decoder::new()
                .decode(&format(), &rect(4, 4), &mut input, &sink.collector())
                .await
                .unwrap_or_else(|e| panic!("length {len} failed: {e}"));

            match sink.events().as_slice() {
                [VncEvent::JpegImage(_, data)] => {
                    assert_eq!(data.len(), len, "wrong payload length for {len}")
                }
                other => panic!("length {len}: {other:?}"),
            }
            assert_eq!(input, &[0xff], "length {len} left the stream misaligned");
        }
    }

    // ------------------------------------------------------------- copy filter

    #[tokio::test]
    async fn a_short_copy_rectangle_is_sent_uncompressed() {
        // Under twelve bytes Tight skips zlib, because the header would cost more than
        // the pixels. Three bytes per pixel on the wire become four in the framebuffer.
        let sink = decode(&[ctrl(BASIC_COPY, 0), 1, 2, 3, 4, 5, 6, 7, 8, 9], 3, 1)
            .await
            .unwrap();

        let (_, pixels) = sink.image();
        let mut expected = Vec::new();
        expected.extend(bgra(1, 2, 3));
        expected.extend(bgra(4, 5, 6));
        expected.extend(bgra(7, 8, 9));
        assert_eq!(pixels, expected);
    }

    #[tokio::test]
    async fn a_longer_copy_rectangle_comes_through_zlib() {
        // Twelve bytes and up is the compressed path, with its own length prefix.
        let rgb: Vec<u8> = vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
        let compressed = deflate(&rgb);
        let mut bytes = vec![ctrl(BASIC_COPY, 0)];
        bytes.extend(tight_len(compressed.len()));
        bytes.extend_from_slice(&compressed);

        let sink = decode(&bytes, 2, 2).await.unwrap();

        let (_, pixels) = sink.image();
        let mut expected = Vec::new();
        for chunk in rgb.chunks(3) {
            expected.extend(bgra(chunk[0], chunk[1], chunk[2]));
        }
        assert_eq!(pixels, expected);
    }

    // ---------------------------------------------------------- palette filter

    #[tokio::test]
    async fn a_two_colour_rectangle_is_one_bit_per_pixel() {
        // The mono case packs eight pixels into a byte, most significant bit first, and
        // starts a fresh byte on every row. Getting the bit order backwards mirrors
        // every glyph on the screen, which is what this pins down.
        let red = [255, 0, 0];
        let blue = [0, 0, 255];
        let mut bytes = vec![ctrl(BASIC_FILTERED, 0), 1, 1];
        bytes.extend_from_slice(&red);
        bytes.extend_from_slice(&blue);
        // Row 0 alternating from red, row 1 alternating from blue.
        bytes.extend_from_slice(&[0b0101_0101, 0b1010_1010]);

        let sink = decode(&bytes, 8, 2).await.unwrap();

        let (_, pixels) = sink.image();
        let mut expected = Vec::new();
        for _ in 0..4 {
            expected.extend(bgra(255, 0, 0));
            expected.extend(bgra(0, 0, 255));
        }
        for _ in 0..4 {
            expected.extend(bgra(0, 0, 255));
            expected.extend(bgra(255, 0, 0));
        }
        assert_eq!(pixels, expected);
    }

    #[tokio::test]
    async fn a_small_palette_is_one_byte_per_pixel() {
        // Three colours and up: a whole byte of index per pixel, however few colours
        // there are.
        let mut bytes = vec![ctrl(BASIC_FILTERED, 0), 1, 2];
        bytes.extend_from_slice(&[10, 11, 12]); // index 0
        bytes.extend_from_slice(&[20, 21, 22]); // index 1
        bytes.extend_from_slice(&[30, 31, 32]); // index 2
        bytes.extend_from_slice(&[2, 0, 1, 0]);

        let sink = decode(&bytes, 4, 1).await.unwrap();

        let (_, pixels) = sink.image();
        let mut expected = Vec::new();
        expected.extend(bgra(30, 31, 32));
        expected.extend(bgra(10, 11, 12));
        expected.extend(bgra(20, 21, 22));
        expected.extend(bgra(10, 11, 12));
        assert_eq!(pixels, expected);
    }

    #[tokio::test]
    async fn a_palette_index_past_the_end_is_refused() {
        // The index is a whole byte, so it reaches 255 whatever the palette holds. A
        // server only has to send one byte to get here, so it is worth a test of its
        // own.
        let mut bytes = vec![ctrl(BASIC_FILTERED, 0), 1, 2];
        bytes.extend_from_slice(&[10, 11, 12]);
        bytes.extend_from_slice(&[20, 21, 22]);
        bytes.extend_from_slice(&[30, 31, 32]);
        bytes.extend_from_slice(&[0, 200, 0, 0]);

        let result = decode(&bytes, 4, 1).await;

        assert!(
            matches!(result, Err(VncError::InvalidImageData)),
            "expected a refusal, got {:?}",
            result.map(|s| s.images())
        );
    }

    // --------------------------------------------------------- gradient filter

    #[tokio::test]
    async fn the_gradient_filter_predicts_from_the_neighbours() {
        // Each channel arrives as a difference from a prediction made out of the pixel
        // to the left, the one above, and the one above-left. On the first row the
        // prediction is just the pixel to the left, so these three pixels accumulate.
        let mut bytes = vec![ctrl(BASIC_FILTERED, 0), 2];
        bytes.extend_from_slice(&[10, 20, 30, 1, 2, 3, 5, 5, 5]);

        let sink = decode(&bytes, 3, 1).await.unwrap();

        let (_, pixels) = sink.image();
        // 10,20,30 then +1,+2,+3 then +5,+5,+5.
        let channels: Vec<[u8; 3]> = pixels
            .chunks_exact(4)
            .map(|px| [px[2], px[1], px[0]])
            .collect();
        assert_eq!(channels, vec![[10, 20, 30], [11, 22, 33], [16, 27, 38]]);

        // Unlike every other filter, the gradient path never sets the alpha byte.
        // Pinned rather than corrected, so that a change to it is deliberate: a caller
        // that reads the alpha byte needs every filter to agree on it.
        assert!(
            pixels.chunks_exact(4).all(|px| px[3] == 0),
            "the gradient filter now sets alpha, unlike before"
        );
    }

    // ---------------------------------------------------------- malformed input

    #[tokio::test]
    async fn png_in_a_standard_tight_rectangle_is_refused() {
        // PNG belongs to TightPNG, which this client never negotiates.
        let result = decode(&[ctrl(PNG, 0)], 2, 2).await;
        assert!(
            matches!(result, Err(VncError::InvalidImageData)),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn an_unknown_compression_is_refused() {
        // Compression 11 has the high bit of the nibble set but is not fill, jpeg or
        // png, so there is nothing to do but refuse it.
        let result = decode(&[ctrl(11, 0)], 2, 2).await;
        assert!(
            matches!(result, Err(VncError::InvalidImageData)),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn an_unknown_filter_is_refused() {
        // Filters are copy, palette and gradient. A fourth would leave us guessing at
        // the length of what follows.
        let result = decode(&[ctrl(BASIC_FILTERED, 0), 3], 2, 2).await;
        assert!(
            matches!(result, Err(VncError::InvalidImageData)),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn an_unsupported_pixel_format_is_refused_rather_than_panicking() {
        // The colour channels have to leave one byte of the pixel free for alpha; a
        // server that ignored our SetPixelFormat can send anything.
        let mut odd = format();
        odd.red_max = 31;
        odd.green_max = 63;
        odd.blue_max = 31;
        odd.red_shift = 11;
        odd.green_shift = 5;
        odd.blue_shift = 0;

        let sink = Sink::default();
        let mut input = &[ctrl(FILL, 0), 1, 2, 3][..];
        let result = Decoder::new()
            .decode(&odd, &rect(2, 2), &mut input, &sink.collector())
            .await;

        assert!(
            matches!(result, Err(VncError::WrongPixelFormat)),
            "{result:?}"
        );
    }

    // -------------------------------------------------------------- zlib streams

    #[tokio::test]
    async fn a_zlib_stream_persists_across_rectangles() {
        // The four streams stay open for the whole session, so a rectangle can only be
        // decompressed in the context the previous one left behind. Decoding each
        // rectangle with a fresh decompressor would work on the first and fail on the
        // second, which is why both are checked here on one decoder.
        let first: Vec<u8> = (0..12u8).collect();
        let second: Vec<u8> = (100..112u8).collect();
        let chunks = deflate_stream(&[&first, &second]);

        let mut decoder = Decoder::new();
        for (rgb, compressed) in [(&first, &chunks[0]), (&second, &chunks[1])] {
            let mut bytes = vec![ctrl(BASIC_COPY, 0)];
            bytes.extend(tight_len(compressed.len()));
            bytes.extend_from_slice(compressed);

            let sink = Sink::default();
            let mut input = &bytes[..];
            decoder
                .decode(&format(), &rect(2, 2), &mut input, &sink.collector())
                .await
                .expect("a rectangle continuing the same zlib stream");

            let expected: Vec<u8> = rgb.chunks(3).flat_map(|c| bgra(c[0], c[1], c[2])).collect();
            assert_eq!(sink.image().1, expected);
        }
    }

    #[tokio::test]
    async fn the_reset_bit_starts_the_stream_over() {
        // A server that resets a stream sets the matching bit in the control byte, and
        // what follows is a new zlib stream with its own header. Without honouring the
        // reset the decompressor would still be mid-stream and reject it.
        let first: Vec<u8> = (0..12u8).collect();
        let second: Vec<u8> = (50..62u8).collect();

        let mut decoder = Decoder::new();

        let compressed = deflate(&first);
        let mut bytes = vec![ctrl(BASIC_COPY, 0)];
        bytes.extend(tight_len(compressed.len()));
        bytes.extend_from_slice(&compressed);
        let sink = Sink::default();
        decoder
            .decode(&format(), &rect(2, 2), &mut &bytes[..], &sink.collector())
            .await
            .unwrap();

        // An independent stream, announced by resetting stream 0.
        let compressed = deflate(&second);
        let mut bytes = vec![ctrl(BASIC_COPY, 1)];
        bytes.extend(tight_len(compressed.len()));
        bytes.extend_from_slice(&compressed);
        let sink = Sink::default();
        decoder
            .decode(&format(), &rect(2, 2), &mut &bytes[..], &sink.collector())
            .await
            .expect("a reset stream should start clean");

        let expected: Vec<u8> = second
            .chunks(3)
            .flat_map(|c| bgra(c[0], c[1], c[2]))
            .collect();
        assert_eq!(sink.image().1, expected);
    }

    #[tokio::test]
    async fn a_truncated_payload_is_an_error() {
        // The length prefix promises more than the stream holds, which is what a
        // rectangle cut short by a dropped connection looks like.
        let mut bytes = vec![ctrl(JPEG, 0)];
        bytes.extend(tight_len(100));
        bytes.extend_from_slice(&[0; 10]);

        let result = decode(&bytes, 4, 4).await;
        assert!(matches!(result, Err(VncError::IoError(_))), "{result:?}");
    }
}

mod cursor {
    use crate::codec::testing::{format, rect, Sink};
    use crate::codec::CursorDecoder as Decoder;
    use crate::{VncError, VncEvent};

    /// The cursor arrives as pixels followed by a one-bit-per-pixel mask, so it is the
    /// only decoder whose output depends on two separate runs of bytes lining up.
    async fn decode(
        pixels: &[u8],
        mask: &[u8],
        width: u16,
        height: u16,
    ) -> Result<Vec<u8>, VncError> {
        let mut bytes = pixels.to_vec();
        bytes.extend_from_slice(mask);
        let sink = Sink::default();
        Decoder::new()
            .decode(
                &format(),
                &rect(width, height),
                &mut &bytes[..],
                &sink.collector(),
            )
            .await?;
        match sink.events().as_slice() {
            [VncEvent::SetCursor(_, image)] => Ok(image.clone()),
            other => panic!("expected one SetCursor, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn the_mask_becomes_the_alpha_channel() {
        // A set bit means opaque. The bits run from the most significant down, so the
        // leftmost pixel of a row is the top bit -- reversing that would mirror the
        // pointer's transparency against its picture.
        let pixels = [1, 2, 3, 99, 4, 5, 6, 99];
        let image = decode(&pixels, &[0b1000_0000], 2, 1).await.unwrap();

        assert_eq!(
            image,
            vec![1, 2, 3, 255, 4, 5, 6, 0],
            "the first pixel should be opaque and the second fully transparent"
        );
    }

    #[tokio::test]
    async fn the_colour_bytes_are_left_as_they_arrived() {
        // Only the alpha byte is written; the other three are the server's.
        let pixels = [10, 20, 30, 0];
        let image = decode(&pixels, &[0b1000_0000], 1, 1).await.unwrap();

        assert_eq!(&image[..3], &[10, 20, 30]);
    }

    #[tokio::test]
    async fn each_mask_row_starts_on_a_fresh_byte() {
        // Nine pixels a row needs two mask bytes, and the second holds one bit and
        // seven of padding. Packing the rows continuously instead would shift the
        // transparency of every row after the first.
        let pixels = vec![7u8; 9 * 2 * 4];
        // Row 0: first pixel opaque. Row 1: ninth pixel opaque.
        let mask = [0b1000_0000, 0b0000_0000, 0b0000_0000, 0b1000_0000];

        let image = decode(&pixels, &mask, 9, 2).await.unwrap();

        let alpha: Vec<u8> = image.chunks_exact(4).map(|px| px[3]).collect();
        let mut expected = vec![0u8; 9 * 2];
        expected[0] = 255; // row 0, first pixel
        expected[9 + 8] = 255; // row 1, ninth pixel -- the one in the padded byte
        assert_eq!(alpha, expected);
    }

    #[tokio::test]
    async fn a_cursor_at_any_other_depth_is_refused() {
        // The loop writes four bytes a pixel, so a 16-bit cursor would run off the end
        // of the buffer -- which a server could arrange by sending one.
        let mut shallow = format();
        shallow.bits_per_pixel = 16;

        let sink = Sink::default();
        let result = Decoder::new()
            .decode(
                &shallow,
                &rect(2, 2),
                &mut &[0u8; 32][..],
                &sink.collector(),
            )
            .await;

        assert!(
            matches!(result, Err(VncError::WrongPixelFormat)),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn a_pixel_format_with_no_room_for_alpha_is_refused() {
        // There has to be a spare byte in the pixel for the mask to become.
        let mut packed = format();
        packed.red_max = 31;
        packed.green_max = 63;
        packed.blue_max = 31;
        packed.red_shift = 11;
        packed.green_shift = 5;
        packed.blue_shift = 0;

        let sink = Sink::default();
        let result = Decoder::new()
            .decode(&packed, &rect(1, 1), &mut &[0u8; 8][..], &sink.collector())
            .await;

        assert!(
            matches!(result, Err(VncError::WrongPixelFormat)),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn a_cursor_missing_its_mask_is_an_error() {
        // The pixels arrive and the mask does not, which is what a cursor cut short by
        // a dropped connection looks like.
        let sink = Sink::default();
        let result = Decoder::new()
            .decode(
                &format(),
                &rect(2, 2),
                &mut &[0u8; 16][..],
                &sink.collector(),
            )
            .await;

        assert!(matches!(result, Err(VncError::IoError(_))), "{result:?}");
    }
}

mod raw {
    use crate::codec::testing::{format, rect, Sink};
    use crate::codec::RawDecoder as Decoder;
    use crate::VncError;

    #[tokio::test]
    async fn pixels_are_passed_through_untouched() {
        // Raw is the mandatory encoding and the only one with no transformation: the
        // bytes on the wire are already in the negotiated format.
        let pixels: Vec<u8> = (0..2 * 2 * 4).collect();
        let sink = Sink::default();
        let mut input = &pixels[..];

        Decoder::new()
            .decode(&format(), &rect(2, 2), &mut input, &sink.collector())
            .await
            .expect("a complete raw rectangle should decode");

        let (got, data) = sink.image();
        assert_eq!((got.x, got.y, got.width, got.height), (0, 0, 2, 2));
        assert_eq!(data, pixels, "raw pixels must not be reinterpreted");
    }

    #[tokio::test]
    async fn the_rectangle_is_sized_from_the_pixel_format_not_the_data() {
        // Four bytes per pixel at 32bpp: a 3x1 rectangle is twelve bytes, and the
        // trailing byte here must be left on the stream for the next rectangle.
        let pixels = [9u8; 13];
        let sink = Sink::default();
        let mut input = &pixels[..];

        Decoder::new()
            .decode(&format(), &rect(3, 1), &mut input, &sink.collector())
            .await
            .unwrap();

        assert_eq!(sink.image().1.len(), 12);
        assert_eq!(input.len(), 1, "read past the end of the rectangle");
    }

    #[tokio::test]
    async fn a_truncated_rectangle_is_an_error_not_a_short_image() {
        // A server that promises 2x2 and sends three pixels' worth has to fail here.
        // Accepting it would hand the caller a buffer shorter than the rect it is
        // told to draw into.
        let sink = Sink::default();
        let mut input = &[0u8; 12][..];

        let result = Decoder::new()
            .decode(&format(), &rect(2, 2), &mut input, &sink.collector())
            .await;

        assert!(
            matches!(result, Err(VncError::IoError(_))),
            "expected an unexpected-eof, got {result:?}"
        );
        assert!(sink.images().is_empty(), "emitted a partial image");
    }

    #[tokio::test]
    async fn an_implausible_rectangle_is_refused_before_allocating() {
        // 65535x65535 at four bytes a pixel is 17GB. The size is the server's word
        // alone, so it has to be checked before it becomes an allocation.
        let sink = Sink::default();
        let mut input = &[][..];

        let result = Decoder::new()
            .decode(
                &format(),
                &rect(u16::MAX, u16::MAX),
                &mut input,
                &sink.collector(),
            )
            .await;

        assert!(
            matches!(result, Err(VncError::InvalidImageData)),
            "{result:?}"
        );
    }
}
