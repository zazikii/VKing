//! Embedded VKing PNG logo. Decoded once with GTK's own PNG loader: gdk-pixbuf would hand it
//! to glycin, which starts a sandboxed loader process that lives as long as VKing. The pixels
//! are box-downscaled on the CPU so the logo stays crisp on GTK 4.14, which has no mipmaps.

use std::cell::OnceCell;
use std::rc::Rc;

use gtk4::prelude::*;
use gtk4::{Image, gdk, glib};

const VKING_LOGO_PNG: &[u8] = include_bytes!("../assets/vking-logo.png");
const LOGO_FORMAT: gdk::MemoryFormat = gdk::MemoryFormat::R8g8b8a8Premultiplied;

/// The decoded logo: premultiplied RGBA8 rows, its side length (it is square) and row stride.
struct DecodedLogo {
    pixels: glib::Bytes,
    size: u32,
    stride: usize,
}

thread_local! {
    static DECODED_LOGO: OnceCell<Option<Rc<DecodedLogo>>> = const { OnceCell::new() };
}

fn decoded_logo() -> Option<Rc<DecodedLogo>> {
    DECODED_LOGO.with(|cell| cell.get_or_init(decode_logo).clone())
}

fn decode_logo() -> Option<Rc<DecodedLogo>> {
    let texture = gdk::Texture::from_bytes(&glib::Bytes::from_static(VKING_LOGO_PNG)).ok()?;
    let (width, height) = (texture.width(), texture.height());
    if width <= 0 || width != height {
        return None;
    }
    let mut downloader = gdk::TextureDownloader::new(&texture);
    downloader.set_format(LOGO_FORMAT);
    let (pixels, stride) = downloader.download_bytes();
    Some(Rc::new(DecodedLogo {
        pixels,
        size: width as u32,
        stride,
    }))
}

fn logo_texture(size: u32) -> Option<gdk::Texture> {
    let logo = decoded_logo()?;
    let size = size.min(logo.size);
    let pixels = downscale_square_rgba(&logo.pixels, logo.size, logo.stride, size)?;
    let texture = gdk::MemoryTexture::new(
        size as i32,
        size as i32,
        LOGO_FORMAT,
        &glib::Bytes::from_owned(pixels),
        size as usize * 4,
    );
    Some(texture.upcast())
}

/// Build a crisp `gtk4::Image` rendering the VKing logo at `pixel_size x pixel_size`.
pub fn logo_image(pixel_size: i32) -> Image {
    // Render at 2x resolution so HiDPI displays stay sharp.
    let render_px = (pixel_size * 2).clamp(32, 512) as u32;
    let img = match logo_texture(render_px) {
        Some(texture) => Image::from_paintable(Some(&texture)),
        None => Image::from_icon_name("computer-symbolic"),
    };
    img.set_pixel_size(pixel_size);
    img
}

/// Area-average (box filter) downscale of a square premultiplied RGBA8 image to `dst` x `dst`.
/// Returns `None` for empty sizes, upscaling, or pixel data too short for its stride.
pub(crate) fn downscale_square_rgba(
    src: &[u8],
    src_size: u32,
    src_stride: usize,
    dst: u32,
) -> Option<Vec<u8>> {
    if src_size == 0 || dst == 0 || dst > src_size {
        return None;
    }
    let n = src_size as usize;
    let d = dst as usize;
    let row_bytes = n.checked_mul(4)?;
    let needed = src_stride.checked_mul(n - 1)?.checked_add(row_bytes)?;
    if src_stride < row_bytes || src.len() < needed {
        return None;
    }
    // Source range covered by destination index `i`; never empty, ranges tile the source.
    let span = |i: usize| (i * n / d, ((i + 1) * n / d).max(i * n / d + 1));

    let mut out = Vec::with_capacity(d * d * 4);
    for dy in 0..d {
        let (y0, y1) = span(dy);
        for dx in 0..d {
            let (x0, x1) = span(dx);
            let mut sum = [0u32; 4];
            for y in y0..y1 {
                let row = &src[y * src_stride..y * src_stride + row_bytes];
                let (pixels, _) = row[x0 * 4..x1 * 4].as_chunks::<4>();
                for px in pixels {
                    for (acc, &v) in sum.iter_mut().zip(px) {
                        *acc += u32::from(v);
                    }
                }
            }
            let count = ((y1 - y0) * (x1 - x0)) as u32;
            out.extend(sum.iter().map(|&total| ((total + count / 2) / count) as u8));
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::downscale_square_rgba;

    #[test]
    fn downscale_averages_each_block() {
        let src = [0, 0, 0, 0, 4, 8, 12, 16, 8, 16, 24, 32, 12, 24, 36, 48];
        assert_eq!(
            downscale_square_rgba(&src, 2, 8, 1),
            Some(vec![6, 12, 18, 24])
        );
    }

    #[test]
    fn downscale_keeps_uniform_color_at_non_integer_ratio() {
        let src: Vec<u8> = [10u8, 20, 30, 255].repeat(9);
        assert_eq!(
            downscale_square_rgba(&src, 3, 12, 2),
            Some([10u8, 20, 30, 255].repeat(4))
        );
    }

    #[test]
    fn downscale_rejects_short_input() {
        assert_eq!(downscale_square_rgba(&[0u8; 15], 2, 8, 1), None);
    }
}
