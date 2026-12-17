use image::RgbaImage;

pub(super) fn decode(
    bytes: &[u8],
    (width, height): (u32, u32),
    stride: i32,
    bgr: bool,
) -> Option<RgbaImage> {
    let stride = usize::try_from(stride).ok()?;
    let row = (width as usize).checked_mul(4)?;
    let len = (height.checked_sub(1)? as usize)
        .checked_mul(stride)?
        .checked_add(row)?;
    if row == 0 || stride < row || len > bytes.len() || len > 1 << 30 {
        return None;
    }
    let mut pixels = Vec::with_capacity(row * height as usize);
    for line in bytes[..len].chunks(stride) {
        pixels.extend_from_slice(&line[..row]);
    }
    for p in pixels.as_chunks_mut::<4>().0 {
        if bgr {
            p.swap(0, 2);
        }
        p[3] = 255;
    }
    RgbaImage::from_raw(width, height, pixels)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn padded_bgrx_rows_become_opaque_rgba() {
        let data = [1, 2, 3, 0, 9, 9, 9, 9, 4, 5, 6, 0];
        let image = decode(&data, (1, 2), 8, true).unwrap();
        assert_eq!(image.as_raw(), &[3, 2, 1, 255, 6, 5, 4, 255]);
        assert!(decode(&data[..11], (1, 2), 8, true).is_none());
        assert!(decode(&data, (1, 2), -8, true).is_none());
    }
}
