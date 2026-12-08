use super::*;
use std::sync::Mutex;

fn compress(compressor: &mut flate2::Compress, data: &[u8]) -> Vec<u8> {
    let mut output = Vec::with_capacity(1024);
    compressor
        .compress_vec(data, &mut output, flate2::FlushCompress::Sync)
        .unwrap();
    let mut packet = (output.len() as u32).to_be_bytes().to_vec();
    packet.extend(output);
    packet
}

#[tokio::test]
async fn malformed_palette_index_and_runs_return_errors() {
    // 1x1 tiles: packed index 3 into a three-color palette; overlong plain/indexed
    // runs; index 2 into a two-color palette; illegal subencoding; truncated pixel.
    for data in [
        vec![3, 1, 2, 3, 4, 5, 6, 7, 8, 9, 0xc0],
        vec![128, 1, 2, 3, 1],
        vec![130, 1, 2, 3, 4, 5, 6, 128, 1],
        vec![130, 1, 2, 3, 4, 5, 6, 2],
        vec![129, 1, 2, 3],
        vec![0, 1],
    ] {
        let mut compressor = flate2::Compress::new(flate2::Compression::fast(), true);
        let packet = compress(&mut compressor, &data);
        let mut input = packet.as_slice();
        let result = Decoder::new()
            .decode(
                &PixelFormat::rgba(),
                &Rect {
                    x: 0,
                    y: 0,
                    width: 1,
                    height: 1,
                },
                &mut input,
                &|_| async { Ok(()) },
            )
            .await;
        assert!(result.is_err(), "malformed input accepted: {data:?}");
    }
}

#[tokio::test]
async fn valid_modes_and_persistent_compression_preserve_pixels() {
    let mut compressor = flate2::Compress::new(flate2::Compression::fast(), true);
    let mut decoder = Decoder::new();
    // Raw, solid, packed-palette, plain RLE and palette RLE for a two-pixel tile.
    for (data, expected) in [
        (vec![0, 1, 2, 3, 4, 5, 6], vec![1, 2, 3, 255, 4, 5, 6, 255]),
        (vec![1, 1, 2, 3], vec![1, 2, 3, 255, 1, 2, 3, 255]),
        (
            vec![2, 1, 2, 3, 4, 5, 6, 0x40],
            vec![1, 2, 3, 255, 4, 5, 6, 255],
        ),
        (vec![128, 1, 2, 3, 1], vec![1, 2, 3, 255, 1, 2, 3, 255]),
        (
            vec![130, 1, 2, 3, 4, 5, 6, 128, 1],
            vec![1, 2, 3, 255, 1, 2, 3, 255],
        ),
    ] {
        let packet = compress(&mut compressor, &data);
        let mut input = packet.as_slice();
        let output = Mutex::new(Vec::new());
        decoder
            .decode(
                &PixelFormat::rgba(),
                &Rect {
                    x: 0,
                    y: 0,
                    width: 2,
                    height: 1,
                },
                &mut input,
                &|event| {
                    output.lock().unwrap().push(event);
                    async { Ok(()) }
                },
            )
            .await
            .unwrap();
        let VncEvent::RawImage(_, pixels) = output.into_inner().unwrap().remove(0) else {
            panic!("expected pixels");
        };
        assert_eq!(pixels, expected);
    }
}

// Hand-built tiles in the format a native client negotiates (BGRA), with the
// sub-rectangle offsets asserted: a wrong one puts the right pixels in the wrong
// place, which no "did it draw" check would notice.

mod hand_built {
    use super::*;
    use crate::codec::testing::{bgra, deflate, format, rect, Sink};

    /// ZRLE's own framing: a big-endian byte count, then that many bytes of the
    /// session-long zlib stream.
    fn framed(tile_data: &[u8]) -> Vec<u8> {
        let compressed = deflate(tile_data);
        let mut bytes = (compressed.len() as u32).to_be_bytes().to_vec();
        bytes.extend_from_slice(&compressed);
        bytes
    }

    /// A true-colour pixel as ZRLE puts it on the wire.
    ///
    /// With the BGRA format a native client negotiates, the three bytes are the low
    /// three bytes of the pixel directly and alpha is filled in as 255 -- so the wire
    /// order is blue, green, red, not red, green, blue as Tight's copy filter uses.
    fn wire(r: u8, g: u8, b: u8) -> [u8; 3] {
        [b, g, r]
    }

    async fn decode(tile_data: &[u8], width: u16, height: u16) -> Result<Sink, VncError> {
        let sink = Sink::default();
        let bytes = framed(tile_data);
        Decoder::new()
            .decode(
                &format(),
                &rect(width, height),
                &mut &bytes[..],
                &sink.collector(),
            )
            .await?;
        Ok(sink)
    }

    #[tokio::test]
    async fn a_raw_tile_is_three_bytes_a_pixel() {
        // Subencoding 0: no palette, no runs, just pixels.
        let mut tile = vec![0x00];
        for (r, g, b) in [(1, 2, 3), (4, 5, 6), (7, 8, 9), (10, 11, 12)] {
            tile.extend_from_slice(&wire(r, g, b));
        }

        let sink = decode(&tile, 2, 2).await.unwrap();

        let (got, pixels) = sink.image();
        assert_eq!((got.x, got.y, got.width, got.height), (0, 0, 2, 2));
        let expected: Vec<u8> = [(1, 2, 3), (4, 5, 6), (7, 8, 9), (10, 11, 12)]
            .iter()
            .flat_map(|&(r, g, b)| bgra(r, g, b))
            .collect();
        assert_eq!(pixels, expected);
    }

    #[tokio::test]
    async fn a_single_colour_palette_fills_the_tile() {
        // Subencoding 1: one palette entry and no data at all, which is how ZRLE sends
        // a flat area.
        let mut tile = vec![0x01];
        tile.extend_from_slice(&wire(200, 100, 50));

        let sink = decode(&tile, 2, 2).await.unwrap();

        assert_eq!(sink.image().1, bgra(200, 100, 50).repeat(4));
    }

    #[tokio::test]
    async fn a_two_colour_palette_packs_one_bit_per_pixel_and_realigns_each_row() {
        // Two colours means one bit of index per pixel, and a row always starts on a
        // fresh byte however few pixels the last one used. Carrying the bit position
        // across the row boundary would shear the image.
        let mut tile = vec![0x02];
        tile.extend_from_slice(&wire(255, 0, 0));
        tile.extend_from_slice(&wire(0, 0, 255));
        // Four pixels a row, taken from the top of each byte.
        tile.extend_from_slice(&[0b0101_0000, 0b1010_0000]);

        let sink = decode(&tile, 4, 2).await.unwrap();

        let (red, blue) = (bgra(255, 0, 0), bgra(0, 0, 255));
        let mut expected = Vec::new();
        for colour in [red, blue, red, blue, blue, red, blue, red] {
            expected.extend_from_slice(&colour);
        }
        assert_eq!(sink.image().1, expected);
    }

    #[tokio::test]
    async fn a_sixteen_colour_palette_packs_four_bits_per_pixel() {
        // The widest packed index ZRLE has. Palettes of 5 to 16 all use four bits, so
        // the size of the palette does not tell you the packing.
        let mut tile = vec![0x10];
        for i in 0..16u8 {
            tile.extend_from_slice(&wire(i * 16, i, 255 - i));
        }
        // Two pixels in one byte: index 3 then index 12.
        tile.push(0x3c);

        let sink = decode(&tile, 2, 1).await.unwrap();

        let mut expected = Vec::new();
        expected.extend(bgra(3 * 16, 3, 255 - 3));
        expected.extend(bgra(12 * 16, 12, 255 - 12));
        assert_eq!(sink.image().1, expected);
    }

    #[tokio::test]
    async fn true_colour_runs_repeat_a_pixel() {
        // Subencoding 128: a pixel, then how many times it repeats. The length byte is
        // one less than the run, so zero means one pixel.
        let mut tile = vec![0x80];
        tile.extend_from_slice(&wire(1, 2, 3));
        tile.push(0); // run of 1
        tile.extend_from_slice(&wire(9, 8, 7));
        tile.push(2); // run of 3

        let sink = decode(&tile, 2, 2).await.unwrap();

        let mut expected = Vec::new();
        expected.extend(bgra(1, 2, 3));
        for _ in 0..3 {
            expected.extend(bgra(9, 8, 7));
        }
        assert_eq!(sink.image().1, expected);
    }

    #[tokio::test]
    async fn a_run_longer_than_255_continues_into_another_byte() {
        // 255 means "add 255 and read another", so a full 64x4 tile of one colour is
        // two length bytes. Stopping at the first would leave most of the tile
        // undecoded and the rest of the stream misread.
        let mut tile = vec![0x80];
        tile.extend_from_slice(&wire(7, 7, 7));
        tile.extend_from_slice(&[255, 0]); // 1 + 255 + 0 = 256

        let sink = decode(&tile, 64, 4).await.unwrap();

        let (got, pixels) = sink.image();
        assert_eq!((got.width, got.height), (64, 4));
        assert_eq!(pixels, bgra(7, 7, 7).repeat(256));
    }

    #[tokio::test]
    async fn indexed_runs_carry_the_index_in_the_control_byte() {
        // Subencoding 130: the top bit of each control byte says whether a length
        // follows, and the rest is the palette index.
        let mut tile = vec![0x82];
        tile.extend_from_slice(&wire(10, 20, 30));
        tile.extend_from_slice(&wire(40, 50, 60));
        tile.push(0x00); // index 0, run of 1
        tile.push(0x81); // index 1, length follows
        tile.push(2); // run of 3

        let sink = decode(&tile, 2, 2).await.unwrap();

        let mut expected = Vec::new();
        expected.extend(bgra(10, 20, 30));
        for _ in 0..3 {
            expected.extend(bgra(40, 50, 60));
        }
        assert_eq!(sink.image().1, expected);
    }

    #[tokio::test]
    async fn a_rectangle_wider_than_a_tile_is_emitted_in_pieces() {
        // ZRLE works in 64x64 tiles and the edge ones are short. Each arrives as its
        // own image at its own offset.
        let mut tile = Vec::new();
        for _ in 0..2 {
            tile.push(0x01);
            tile.extend_from_slice(&wire(5, 5, 5));
        }

        let sink = decode(&tile, 65, 1).await.unwrap();

        let rects: Vec<(u16, u16, u16, u16)> = sink
            .images()
            .iter()
            .map(|(r, _)| (r.x, r.y, r.width, r.height))
            .collect();
        assert_eq!(rects, vec![(0, 0, 64, 1), (64, 0, 1, 1)]);
        let sizes: Vec<usize> = sink.images().iter().map(|(_, p)| p.len()).collect();
        assert_eq!(sizes, vec![64 * 4, 4]);
    }

    #[tokio::test]
    async fn a_tall_rectangle_is_split_by_row_as_well() {
        let mut tile = Vec::new();
        for _ in 0..2 {
            tile.push(0x01);
            tile.extend_from_slice(&wire(1, 1, 1));
        }

        let sink = decode(&tile, 1, 65).await.unwrap();

        let rects: Vec<(u16, u16, u16, u16)> = sink
            .images()
            .iter()
            .map(|(r, _)| (r.x, r.y, r.width, r.height))
            .collect();
        assert_eq!(rects, vec![(0, 0, 1, 64), (0, 64, 1, 1)]);
    }

    #[tokio::test]
    async fn a_palette_index_past_the_end_is_refused() {
        // An indexed-RLE control byte carries seven bits of index, so it reaches 127
        // whatever the palette holds.
        let mut tile = vec![0x82];
        tile.extend_from_slice(&wire(10, 20, 30));
        tile.extend_from_slice(&wire(40, 50, 60));
        tile.push(0x05); // index 5 into a palette of 2

        let result = decode(&tile, 2, 2).await;

        assert!(
            matches!(result, Err(VncError::InvalidImageData)),
            "expected a refusal, got {result:?}"
        );
    }

    #[tokio::test]
    async fn an_unknown_subencoding_is_refused() {
        // A palette of 17 with no run-length bit is not a subencoding ZRLE defines.
        // There is no length to skip, so the only safe answer is to stop.
        let mut tile = vec![0x11];
        for i in 0..17u8 {
            tile.extend_from_slice(&wire(i, i, i));
        }

        let result = decode(&tile, 2, 2).await;

        assert!(
            matches!(result, Err(VncError::InvalidImageData)),
            "expected a refusal, got {result:?}"
        );
    }

    #[tokio::test]
    async fn a_truncated_tile_is_an_error() {
        // The tile promises four pixels and the stream holds one.
        let mut tile = vec![0x00];
        tile.extend_from_slice(&wire(1, 2, 3));

        let result = decode(&tile, 2, 2).await;

        assert!(result.is_err(), "a short tile should not decode");
    }

    #[tokio::test]
    async fn an_implausible_payload_is_refused_before_allocating() {
        // The length is four bytes of the server's word. Believing it means a 4GB
        // allocation on request.
        let sink = Sink::default();
        let bytes = u32::MAX.to_be_bytes();
        let result = Decoder::new()
            .decode(&format(), &rect(2, 2), &mut &bytes[..], &sink.collector())
            .await;

        assert!(
            matches!(result, Err(VncError::InvalidImageData)),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn the_zlib_stream_persists_across_rectangles() {
        // One stream for the whole session, so the second rectangle can only be read in
        // the state the first left behind.
        let mut compress = flate2::Compress::new(flate2::Compression::default(), true);
        let mut decoder = Decoder::new();

        for colour in [(1u8, 2u8, 3u8), (200, 100, 50)] {
            let mut tile = vec![0x01];
            tile.extend_from_slice(&wire(colour.0, colour.1, colour.2));

            let mut compressed = Vec::with_capacity(tile.len() + 128);
            compress
                .compress_vec(&tile, &mut compressed, flate2::FlushCompress::Sync)
                .unwrap();
            let mut bytes = (compressed.len() as u32).to_be_bytes().to_vec();
            bytes.extend_from_slice(&compressed);

            let sink = Sink::default();
            decoder
                .decode(&format(), &rect(2, 2), &mut &bytes[..], &sink.collector())
                .await
                .expect("a rectangle continuing the same zlib stream");
            assert_eq!(sink.image().1, bgra(colour.0, colour.1, colour.2).repeat(4));
        }
    }
}
