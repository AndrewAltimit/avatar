//! Tiling several pictures of one size into a contact sheet.

/// Tile equally sized RGBA8 `images` left to right, top to bottom, into a grid as near square as
/// possible; cells left over are `background`. Returns the sheet's width, height and pixels.
pub fn contact_sheet(
    images: &[Vec<u8>],
    width: u32,
    height: u32,
    background: [u8; 4],
) -> (u32, u32, Vec<u8>) {
    let columns = (1..).find(|c| c * c >= images.len()).unwrap_or(1);
    let rows = images.len().div_ceil(columns);
    let row_bytes = width as usize * 4;
    let mut sheet = Vec::with_capacity(columns * rows * row_bytes * height as usize);
    for row in 0..rows {
        for y in 0..height as usize {
            for column in 0..columns {
                match images.get(row * columns + column) {
                    Some(image) => sheet.extend_from_slice(&image[y * row_bytes..][..row_bytes]),
                    None => sheet.extend(background.iter().cycle().take(row_bytes)),
                }
            }
        }
    }
    (columns as u32 * width, rows as u32 * height, sheet)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiles_in_reading_order_and_fills_the_rest() {
        let images: Vec<Vec<u8>> = (1..=3u8).map(|v| [v; 4].repeat(2)).collect();
        let (w, h, px) = contact_sheet(&images, 2, 1, [9; 4]);
        assert_eq!((w, h), (4, 2));
        let first: Vec<u8> = px.iter().step_by(4).copied().collect();
        assert_eq!(first, [1, 1, 2, 2, 3, 3, 9, 9]);
        assert_eq!(contact_sheet(&images[..1], 2, 1, [9; 4]).0, 2);
    }
}
