use crate::{Rect, VncError};
use tokio::io::{AsyncRead, AsyncReadExt};

/// 7680x4320: an 8K display, or three 4K ones side by side. 3840x2160 refused a
/// 5K or 6K display at `ServerInit`, before the client had any say in the size.
pub(crate) const MAX_PIXELS: usize = 7680 * 4320;
pub(crate) const MAX_DIMENSION: u16 = 16384;
pub(crate) const MAX_COMPRESSED: usize = 64 * 1024 * 1024;
pub(crate) const MAX_TEXT: usize = 1024 * 1024;
pub(crate) const MAX_NAME: usize = 4096;

pub(crate) fn dimensions(width: u16, height: u16) -> Result<(), VncError> {
    if width == 0
        || height == 0
        || width > MAX_DIMENSION
        || height > MAX_DIMENSION
        || usize::from(width) * usize::from(height) > MAX_PIXELS
    {
        return Err(VncError::InvalidImageData);
    }
    Ok(())
}

pub(crate) fn rectangle(rect: &Rect, screen: (u16, u16)) -> Result<(), VncError> {
    dimensions(rect.width, rect.height)?;
    if u32::from(rect.x) + u32::from(rect.width) > u32::from(screen.0)
        || u32::from(rect.y) + u32::from(rect.height) > u32::from(screen.1)
    {
        return Err(VncError::InvalidImageData);
    }
    Ok(())
}

pub(crate) async fn string<S: AsyncRead + Unpin>(
    reader: &mut S,
    limit: usize,
) -> Result<String, VncError> {
    let length = reader.read_u32().await? as usize;
    if length > limit {
        return Err(VncError::General("VNC string exceeds size limit".into()));
    }
    let mut bytes = vec![0; length];
    reader.read_exact(&mut bytes).await?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_desktops_fit_and_absurd_ones_do_not() {
        for (w, h) in [(5120, 2880), (6016, 3384), (7680, 4320), (11520, 2160)] {
            assert!(dimensions(w, h).is_ok(), "{w}x{h}");
        }
        for (w, h) in [(0, 1), (16385, 1), (7680, 4321), (u16::MAX, u16::MAX)] {
            assert!(dimensions(w, h).is_err(), "{w}x{h}");
        }
    }
}
