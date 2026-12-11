//! Embedded VKing PNG logo loader (renders crisply at HiDPI scales via `gdk-pixbuf`).

use gtk4::gdk_pixbuf::Pixbuf;
use gtk4::{Image, gdk, gio, glib};

const VKING_LOGO_PNG: &[u8] = include_bytes!("../assets/vking-logo.png");

/// Build a crisp `gtk4::Image` rendering the VKing logo at `pixel_size x pixel_size`.
pub fn logo_image(pixel_size: i32) -> Image {
    let stream = gio::MemoryInputStream::from_bytes(&glib::Bytes::from_static(VKING_LOGO_PNG));
    // Decode at 2x resolution so HiDPI displays stay sharp.
    let render_px = (pixel_size * 2).clamp(32, 512);
    if let Ok(pixbuf) =
        Pixbuf::from_stream_at_scale(&stream, render_px, render_px, true, gio::Cancellable::NONE)
    {
        let texture = gdk::Texture::for_pixbuf(&pixbuf);
        let img = Image::from_paintable(Some(&texture));
        img.set_pixel_size(pixel_size);
        img
    } else {
        let fallback = Image::from_icon_name("computer-symbolic");
        fallback.set_pixel_size(pixel_size);
        fallback
    }
}
