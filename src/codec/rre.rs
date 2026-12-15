use crate::{PixelFormat, Rect, VncError, VncEvent};
use std::future::Future;
use tokio::io::{AsyncRead, AsyncReadExt};

pub struct Decoder {}

impl Decoder {
    pub fn new() -> Self {
        Self {}
    }

    /// RFC 6143 section 7.7.1: a background pixel followed by solid
    /// subrectangles. Pixels stay in the client's wire format.
    pub async fn decode<S, F, Fut>(
        &mut self,
        format: &PixelFormat,
        rect: &Rect,
        input: &mut S,
        output_func: &F,
    ) -> Result<(), VncError>
    where
        S: AsyncRead + Unpin,
        F: Fn(VncEvent) -> Fut,
        Fut: Future<Output = Result<(), VncError>>,
    {
        crate::limits::dimensions(rect.width, rect.height)?;
        format.validate()?;
        let bpp = usize::from(format.bits_per_pixel / 8);
        if !matches!(bpp, 1 | 2 | 4) {
            return Err(VncError::WrongPixelFormat);
        }
        let width = usize::from(rect.width);
        let height = usize::from(rect.height);

        let mut background = vec![0_u8; bpp];
        input.read_exact(&mut background).await?;
        let subrects = input.read_u16().await? as usize;

        let mut pixels = Vec::with_capacity(width * height * bpp);
        for _ in 0..width * height {
            pixels.extend_from_slice(&background);
        }

        for _ in 0..subrects {
            let mut color = vec![0_u8; bpp];
            input.read_exact(&mut color).await?;
            let x = usize::from(input.read_u16().await?);
            let y = usize::from(input.read_u16().await?);
            let sub_width = usize::from(input.read_u16().await?);
            let sub_height = usize::from(input.read_u16().await?);
            if sub_width == 0
                || sub_height == 0
                || x + sub_width > width
                || y + sub_height > height
            {
                return Err(VncError::InvalidImageData);
            }
            for row in y..y + sub_height {
                let start = (row * width + x) * bpp;
                for column in 0..sub_width {
                    let offset = start + column * bpp;
                    pixels[offset..offset + bpp].copy_from_slice(&color);
                }
            }
        }

        output_func(VncEvent::RawImage(*rect, pixels)).await?;
        Ok(())
    }
}