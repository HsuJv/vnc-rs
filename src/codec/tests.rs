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

async fn decode_tight(format: &PixelFormat, rect: Rect, bytes: Vec<u8>) -> Vec<u8> {
    let output = Mutex::new(Vec::new());
    TightDecoder::new()
        .decode(format, &rect, &mut bytes.as_slice(), &|event| {
            output.lock().unwrap().push(event);
            async { Ok(()) }
        })
        .await
        .unwrap();
    match output.into_inner().unwrap().remove(0) {
        VncEvent::RawImage(_, pixels) => pixels,
        other => panic!("expected a RawImage, got {other:?}"),
    }
}

fn row(width: u16, height: u16) -> Rect {
    Rect {
        x: 0,
        y: 0,
        width,
        height,
    }
}

#[tokio::test]
async fn tight_gradient_sets_an_opaque_alpha_lane() {
    // Two pixels: the first is predicted as 0, the second from the first.
    let bytes = vec![0x40, 2, 1, 2, 3, 1, 1, 1];
    let pixels = decode_tight(&PixelFormat::rgba(), row(2, 1), bytes).await;
    assert_eq!(pixels, vec![1, 2, 3, 255, 2, 3, 4, 255]);

    // A second row is predicted from the row above.
    let bytes = vec![0x40, 2, 10, 20, 30, 1, 2, 3];
    let pixels = decode_tight(&PixelFormat::rgba(), row(1, 2), bytes).await;
    assert_eq!(pixels, vec![10, 20, 30, 255, 11, 22, 33, 255]);
}

#[tokio::test]
async fn tight_pixels_follow_the_negotiated_byte_order() {
    let mut big_endian = PixelFormat::rgba();
    big_endian.big_endian_flag = 1;
    for (bytes, expected) in [
        // fill
        (vec![0x80, 1, 2, 3], vec![255, 3, 2, 1, 255, 3, 2, 1]),
        // copy
        (vec![0, 1, 2, 3, 4, 5, 6], vec![255, 3, 2, 1, 255, 6, 5, 4]),
        // palette
        (
            vec![0x40, 1, 1, 1, 2, 3, 4, 5, 6, 0x40],
            vec![255, 3, 2, 1, 255, 6, 5, 4],
        ),
        // gradient
        (
            vec![0x40, 2, 1, 2, 3, 1, 1, 1],
            vec![255, 3, 2, 1, 255, 4, 3, 2],
        ),
    ] {
        assert_eq!(decode_tight(&big_endian, row(2, 1), bytes).await, expected);
    }

    // Big-endian BGRA puts red in the lowest byte of the pixel value.
    let mut bgra = PixelFormat::bgra();
    bgra.big_endian_flag = 1;
    let pixels = decode_tight(&bgra, row(1, 1), vec![0x80, 1, 2, 3]).await;
    let value = u32::from_be_bytes(pixels.try_into().unwrap());
    assert_eq!((value >> bgra.red_shift) & 0xff, 1);
    assert_eq!((value >> bgra.green_shift) & 0xff, 2);
    assert_eq!((value >> bgra.blue_shift) & 0xff, 3);
}
