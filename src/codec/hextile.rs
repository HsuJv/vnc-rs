use crate::{PixelFormat, Rect, VncError, VncEvent};
use std::future::Future;
use tokio::io::{AsyncRead, AsyncReadExt};

const TILE: usize = 16;

const RAW: u8 = 1;
const BACKGROUND_SPECIFIED: u8 = 2;
const FOREGROUND_SPECIFIED: u8 = 4;
const ANY_SUBRECTS: u8 = 8;
const SUBRECTS_COLOURED: u8 = 16;

pub struct Decoder {}

impl Decoder {
    pub fn new() -> Self {
        Self {}
    }

    /// RFC 6143 section 7.7.2. Background/foreground colours persist across
    /// tiles of one rectangle and start unset for each rectangle.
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
        let mut pixels = vec![0_u8; width * height * bpp];

        let mut background: Option<Vec<u8>> = None;
        let mut foreground: Option<Vec<u8>> = None;

        let mut tile_y = 0;
        while tile_y < height {
            let tile_height = TILE.min(height - tile_y);
            let mut tile_x = 0;
            while tile_x < width {
                let tile_width = TILE.min(width - tile_x);
                let subencoding = input.read_u8().await?;

                if subencoding & RAW != 0 {
                    for row in 0..tile_height {
                        let start = ((tile_y + row) * width + tile_x) * bpp;
                        let end = start + tile_width * bpp;
                        input.read_exact(&mut pixels[start..end]).await?;
                    }
                } else {
                    if subencoding & BACKGROUND_SPECIFIED != 0 {
                        let mut color = vec![0_u8; bpp];
                        input.read_exact(&mut color).await?;
                        background = Some(color);
                    }
                    let background = background.as_ref().ok_or(VncError::InvalidImageData)?;
                    for row in 0..tile_height {
                        let start = ((tile_y + row) * width + tile_x) * bpp;
                        for column in 0..tile_width {
                            let offset = start + column * bpp;
                            pixels[offset..offset + bpp].copy_from_slice(background);
                        }
                    }

                    if subencoding & FOREGROUND_SPECIFIED != 0 {
                        let mut color = vec![0_u8; bpp];
                        input.read_exact(&mut color).await?;
                        foreground = Some(color);
                    }
                    if subencoding & ANY_SUBRECTS != 0 {
                        let subrects = usize::from(input.read_u8().await?);
                        let coloured = subencoding & SUBRECTS_COLOURED != 0;
                        for _ in 0..subrects {
                            let color = if coloured {
                                let mut color = vec![0_u8; bpp];
                                input.read_exact(&mut color).await?;
                                color
                            } else {
                                foreground
                                    .as_ref()
                                    .ok_or(VncError::InvalidImageData)?
                                    .clone()
                            };
                            let xy = input.read_u8().await?;
                            let wh = input.read_u8().await?;
                            let x = usize::from(xy >> 4);
                            let y = usize::from(xy & 0x0f);
                            let sub_width = usize::from((wh >> 4) + 1);
                            let sub_height = usize::from((wh & 0x0f) + 1);
                            if x + sub_width > tile_width || y + sub_height > tile_height {
                                return Err(VncError::InvalidImageData);
                            }
                            for row in y..y + sub_height {
                                let start = ((tile_y + row) * width + tile_x + x) * bpp;
                                for column in 0..sub_width {
                                    let offset = start + column * bpp;
                                    pixels[offset..offset + bpp].copy_from_slice(&color);
                                }
                            }
                        }
                    }
                }

                tile_x += tile_width;
            }
            tile_y += tile_height;
        }

        output_func(VncEvent::RawImage(*rect, pixels)).await?;
        Ok(())
    }
}