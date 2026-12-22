//! Window icons: the icon a window sets for itself, by name or as pixels,
//! and picking between it and the application's icon. The protocol side,
//! which copies the pixels out of the client's buffers, is in
//! `handlers/toplevel_icon.rs`.

use std::{collections::HashMap, rc::Rc};

use resvg::tiny_skia::{IntSize, Pixmap};
use serde::Serialize;

use crate::apps;

/// The largest side of an icon image a client may set, in pixels. Bigger
/// ones are ignored.
pub const MAX_SIDE: u32 = 1024;
/// Images are scaled down to this side when they are set, which is plenty
/// for the icons rustwm draws, so a client cannot make it hold much memory.
const KEPT_SIDE: u32 = 256;
/// The most images kept of one icon.
pub const MAX_IMAGES: usize = 16;

/// The icon a window set for itself. Two icons are equal only when they are
/// the same one: setting an icon always makes a new one, so comparing them
/// tells whether a drawing with the icon is out of date without comparing
/// pixels.
#[derive(Debug, Clone)]
pub struct WindowIcon(Rc<IconData>);

#[derive(Debug)]
struct IconData {
    /// A name to look up in the icon theme.
    name: Option<String>,
    /// The same picture in different sizes, used when the theme does not
    /// have the name.
    images: Vec<Pixmap>,
}

impl PartialEq for WindowIcon {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for WindowIcon {}

/// A window's own icon in `rustwmctl test state`.
#[derive(Debug, Serialize)]
pub struct IconState {
    name: Option<String>,
    /// The widths of the images kept.
    sizes: Vec<u32>,
}

impl WindowIcon {
    /// `None` when neither the name nor the images are usable, which leaves
    /// the window with its application's icon.
    pub fn new(name: Option<String>, images: Vec<Pixmap>) -> Option<Self> {
        // The name comes from the client, and `apps::load_icon` would open
        // an absolute path, whatever file it is.
        let name = name.filter(|name| !name.is_empty() && !name.contains('/'));
        if name.is_none() && images.is_empty() {
            return None;
        }
        let images = images.into_iter().filter_map(shrink).collect();
        Some(Self(Rc::new(IconData { name, images })))
    }

    pub fn state(&self) -> IconState {
        IconState {
            name: self.0.name.clone(),
            sizes: self.0.images.iter().map(Pixmap::width).collect(),
        }
    }
}

/// Icons loaded from the icon theme, by name and pixel size; `None` when the
/// icon was not found.
#[derive(Default)]
pub struct IconCache(HashMap<(String, u32), Option<Pixmap>>);

impl IconCache {
    /// The icon to draw for a window, `size` pixels wide and high: its `own`
    /// icon, or else its application's, called `app_icon`.
    pub fn window_icon(
        &mut self,
        own: Option<&WindowIcon>,
        app_icon: Option<&str>,
        size: u32,
    ) -> Option<Pixmap> {
        own.and_then(|icon| self.own_icon(icon, size))
            .or_else(|| self.themed(app_icon?, size))
    }

    fn own_icon(&mut self, icon: &WindowIcon, size: u32) -> Option<Pixmap> {
        let IconData { name, images } = &*icon.0;
        name.as_deref()
            .and_then(|name| self.themed(name, size))
            .or_else(|| apps::fit_pixmap(best_image(images, size)?, size))
    }

    /// Application icon `name` from the icon theme.
    pub fn themed(&mut self, name: &str, size: u32) -> Option<Pixmap> {
        self.get_or_load(name, size, apps::load_icon)
    }

    /// Icon `name`, loaded with `load` the first time.
    pub fn get_or_load(
        &mut self,
        name: &str,
        size: u32,
        load: impl FnOnce(&str, u32) -> Option<Pixmap>,
    ) -> Option<Pixmap> {
        self.0
            .entry((name.to_string(), size))
            .or_insert_with(|| load(name, size))
            .clone()
    }
}

/// An image from the bytes of a `wl_shm` buffer in ARGB8888 or, if `opaque`,
/// XRGB8888: rows without padding, each pixel in memory order B, G, R, A.
/// `None` when the size does not match the bytes.
pub fn image_from_shm(mut bytes: Vec<u8>, width: u32, height: u32, opaque: bool) -> Option<Pixmap> {
    for pixel in bytes.as_chunks_mut::<4>().0 {
        let [b, g, r, a] = *pixel;
        let a = if opaque { 255 } else { a };
        // A premultiplied colour is never above its alpha; tiny-skia relies
        // on that, but the client may have got it wrong.
        *pixel = [r.min(a), g.min(a), b.min(a), a];
    }
    Pixmap::from_vec(bytes, IntSize::from_wh(width, height)?)
}

fn side(image: &Pixmap) -> u32 {
    image.width().max(image.height())
}

fn shrink(image: Pixmap) -> Option<Pixmap> {
    if side(&image) <= KEPT_SIDE {
        return Some(image);
    }
    apps::fit_pixmap(&image, KEPT_SIDE)
}

/// The image that looks best at `size`: the smallest at least that big, or
/// else the biggest.
fn best_image(images: &[Pixmap], size: u32) -> Option<&Pixmap> {
    images
        .iter()
        .filter(|image| side(image) >= size)
        .min_by_key(|image| side(image))
        .or_else(|| images.iter().max_by_key(|image| side(image)))
}

#[cfg(test)]
mod tests {
    use resvg::tiny_skia::Color;

    use super::*;

    fn image(side: u32) -> Pixmap {
        let mut image = Pixmap::new(side, side).unwrap();
        image.fill(Color::from_rgba8(255, 0, 0, 255));
        image
    }

    fn rgba(image: &Pixmap, x: u32, y: u32) -> [u8; 4] {
        let pixel = image.pixel(x, y).unwrap();
        [pixel.red(), pixel.green(), pixel.blue(), pixel.alpha()]
    }

    #[test]
    fn shm_pixels_are_little_endian_argb() {
        let bytes = vec![1, 2, 3, 255, 10, 20, 30, 40];
        let image = image_from_shm(bytes, 2, 1, false).unwrap();
        assert_eq!(rgba(&image, 0, 0), [3, 2, 1, 255]);
        assert_eq!(rgba(&image, 1, 0), [30, 20, 10, 40]);
    }

    #[test]
    fn xrgb_ignores_the_fourth_byte() {
        let image = image_from_shm(vec![1, 2, 3, 0], 1, 1, true).unwrap();
        assert_eq!(rgba(&image, 0, 0), [3, 2, 1, 255]);
    }

    #[test]
    fn colours_above_their_alpha_are_cut_to_it() {
        let image = image_from_shm(vec![200, 5, 255, 10], 1, 1, false).unwrap();
        assert_eq!(rgba(&image, 0, 0), [10, 5, 10, 10]);
    }

    #[test]
    fn bytes_must_match_the_size() {
        assert!(image_from_shm(vec![0; 4], 2, 1, false).is_none());
        assert!(image_from_shm(Vec::new(), 0, 0, false).is_none());
    }

    #[test]
    fn best_image_is_the_smallest_big_enough_or_the_biggest() {
        let images = [image(128), image(32), image(64)];
        let best = |size| best_image(&images, size).map(side);
        assert_eq!(best(24), Some(32));
        assert_eq!(best(48), Some(64));
        assert_eq!(best(64), Some(64));
        assert_eq!(best(200), Some(128));
        assert!(best_image(&[], 48).is_none());
    }

    #[test]
    fn big_images_are_shrunk_when_set() {
        let icon = WindowIcon::new(None, vec![image(MAX_SIDE), image(48)]).unwrap();
        assert_eq!(icon.state().sizes, [KEPT_SIDE, 48]);
    }

    #[test]
    fn unusable_icons_are_none() {
        assert!(WindowIcon::new(None, Vec::new()).is_none());
        assert!(WindowIcon::new(Some(String::new()), Vec::new()).is_none());
        // A path could be any file, such as an endless device.
        assert!(WindowIcon::new(Some("/dev/zero".into()), Vec::new()).is_none());
    }

    #[test]
    fn setting_the_same_picture_again_is_a_different_icon() {
        let first = WindowIcon::new(None, vec![image(48)]).unwrap();
        let second = WindowIcon::new(None, vec![image(48)]).unwrap();
        assert_eq!(first, first.clone());
        assert_ne!(first, second);
    }

    #[test]
    fn images_are_used_when_the_theme_lacks_the_name() {
        let name = Some("rustwm-test-no-such-icon".to_string());
        let icon = WindowIcon::new(name, vec![image(96)]).unwrap();
        let drawn = IconCache::default()
            .window_icon(Some(&icon), None, 48)
            .unwrap();
        assert_eq!((drawn.width(), drawn.height()), (48, 48));
        assert_eq!(rgba(&drawn, 24, 24), [255, 0, 0, 255]);
    }

    #[test]
    fn a_window_without_its_own_icon_gets_its_applications() {
        let mut cache = IconCache::default();
        cache.get_or_load("app", 48, |_, size| Some(image(size)));
        assert!(cache.window_icon(None, Some("app"), 48).is_some());
        assert!(cache.window_icon(None, None, 48).is_none());
    }
}
