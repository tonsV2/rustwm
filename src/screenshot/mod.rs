//! Screenshots rustwm takes itself: Print opens an overlay to select an area,
//! a screen or a window in (`overlay.rs`), Shift+Print saves the output under
//! the pointer and Alt+Print the focused window. Each is saved as a PNG file,
//! copied to the clipboard and announced with a notification.
//!
//! The picture is drawn on the event loop (`crate::handlers::capture`).
//! Encoding and writing it take long enough to drop frames, so a thread of
//! their own does that and reports back through a channel.

mod clipboard;
mod draw;
mod file;
mod glide;
mod machine;
mod overlay;

use std::{
    path::PathBuf,
    sync::{Arc, mpsc},
    thread,
};

use anyhow::Context;
use chrono::{Local, NaiveDateTime};
use fontdue::Font;
use resvg::tiny_skia::{IntSize, Pixmap};
use smithay::{
    reexports::calloop::{LoopHandle, channel},
    wayland::selection::data_device::set_data_device_selection,
};
use tracing::{info, warn};

pub use self::{
    clipboard::{PNG_MIME, send_png},
    overlay::OverlayState,
};
use self::{machine::Remembered, overlay::Overlay};
use crate::{
    capture::{self, Subject},
    commands::{self, Helpers},
    focus::WindowId,
    layout::Rect,
    state::State,
};

/// Says that `$SCREENSHOT` was saved and opens it when the notification is
/// clicked: mako invokes the action called `default` then. `notify-send`
/// runs until the notification is gone, so `timeout` bounds how long the
/// click is waited for; `--foreground` keeps `notify-send` in the process
/// group that [`Helpers`] stops. The viewer leaves that group with
/// `setsid`, so it stays open when rustwm exits.
const NOTIFY_SAVED: &str = r#"action="$(timeout --foreground 600 notify-send --app-name=rustwm --icon="$SCREENSHOT" --action=default=Open "Screenshot saved" "$(basename "$SCREENSHOT")")" || exit
if [ "$action" = default ]; then setsid -f xdg-open "$SCREENSHOT"; fi"#;

const NOTIFY_NOT_TAKEN: &str = r#"notify-send --app-name=rustwm "Screenshot not taken" "$REASON""#;

const NOTIFY_NOT_SAVED: &str = r#"notify-send --app-name=rustwm "Screenshot not saved" "It is only in the clipboard; the log says why.""#;

/// A drawn picture: rows of red, green, blue and alpha bytes, top row first.
/// Colours are premultiplied with the alpha.
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// The pointer, apart from the screen under it.
pub struct PointerImage {
    pub image: Image,
    /// Its top left corner on the output, in physical pixels.
    pub at: (i32, i32),
}

impl Image {
    fn into_png(mut self) -> anyhow::Result<Vec<u8>> {
        self.make_opaque();
        let size = IntSize::from_wh(self.width, self.height).context("the picture is empty")?;
        let pixmap =
            Pixmap::from_vec(self.pixels, size).context("the picture has the wrong size")?;
        pixmap.encode_png().context("cannot encode the picture")
    }

    /// A client can draw translucent pixels it declared opaque. The screen
    /// ignores their alpha, so a picture of it must too.
    fn make_opaque(&mut self) {
        let (pixels, _) = self.pixels.as_chunks_mut::<4>();
        for [_, _, _, alpha] in pixels {
            *alpha = u8::MAX;
        }
    }

    /// Draws `image` over this picture with its top left corner at `x`, `y`,
    /// which may lie outside it.
    fn draw_over(&mut self, image: &Image, (x, y): (i32, i32)) {
        for (i, source) in image.pixels.as_chunks::<4>().0.iter().enumerate() {
            let x = x + (i as u32 % image.width) as i32;
            let y = y + (i as u32 / image.width) as i32;
            if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
                continue;
            }
            let first = (y as usize * self.width as usize + x as usize) * 4;
            let under = u16::from(u8::MAX - source[3]);
            for (byte, &over) in self.pixels[first..first + 4].iter_mut().zip(source) {
                let shown = (u16::from(*byte) * under + 127) / 255;
                *byte = over.saturating_add(shown as u8);
            }
        }
    }

    /// The pixels in `rect`, which must lie inside the picture.
    fn crop(&self, rect: Rect) -> Image {
        let row = rect.width as usize * 4;
        let stride = self.width as usize * 4;
        let first = rect.y as usize * stride + rect.x as usize * 4;
        let pixels = (0..rect.height as usize)
            .flat_map(|y| &self.pixels[first + y * stride..][..row])
            .copied()
            .collect();
        Image {
            width: rect.width as u32,
            height: rect.height as u32,
            pixels,
        }
    }
}

/// A picture on its way to a file.
struct Job {
    image: Image,
    taken: NaiveDateTime,
    /// `screenshot.directory` from the config.
    directory: Option<String>,
}

/// A finished [`Job`].
struct Saved {
    png: Arc<[u8]>,
    path: anyhow::Result<PathBuf>,
}

/// The thread that encodes and writes screenshots, one at a time so the
/// clipboard ends up with the latest.
pub struct Screenshots {
    jobs: mpsc::Sender<Job>,
    notifications: Helpers,
    overlay: Option<Overlay>,
    remembered: Remembered,
    /// The overlay's, loaded on first use; the inner `None` means no font was
    /// found.
    font: Option<Option<Font>>,
}

impl Screenshots {
    pub fn new(loop_handle: &LoopHandle<'static, State>) -> anyhow::Result<Self> {
        let (jobs, queue) = mpsc::channel::<Job>();
        let (sender, receiver) = channel::channel();
        loop_handle
            .insert_source(receiver, |event, _, state| {
                if let channel::Event::Msg(saved) = event {
                    state.screenshot_saved(saved);
                }
            })
            .map_err(|err| anyhow::anyhow!("failed to listen for saved screenshots: {err}"))?;
        thread::Builder::new()
            .name("screenshot".into())
            .spawn(move || {
                for job in queue {
                    match save(job) {
                        // Fails only when the compositor is shutting down.
                        Ok(saved) => drop(sender.send(saved)),
                        Err(err) => warn!(?err, "screenshot failed"),
                    }
                }
            })
            .context("failed to start the screenshot thread")?;
        Ok(Self {
            jobs,
            notifications: Helpers::default(),
            overlay: None,
            remembered: Remembered::default(),
            font: None,
        })
    }
}

/// Fails when there is no PNG at all. One that cannot be written is still
/// good for the clipboard.
fn save(job: Job) -> anyhow::Result<Saved> {
    let png = job.image.into_png()?;
    let path = file::directory(job.directory.as_deref())
        .and_then(|directory| file::write_new(&directory, job.taken, &png));
    Ok(Saved {
        png: png.into(),
        path,
    })
}

impl State {
    /// Saves what the output under the pointer shows, without the pointer
    /// and the level or desktop indicator.
    pub fn screenshot_screen(&mut self) {
        let under_pointer = self
            .seat
            .get_pointer()
            .and_then(|pointer| {
                let outputs = self.space.output_under(pointer.current_location());
                outputs.into_iter().next()
            })
            .cloned();
        let Some(output) = under_pointer.or_else(|| self.active_output()) else {
            return;
        };
        let Some(region) = capture::output_rect(&output) else {
            return;
        };
        self.hide_indicator();
        let subject = Subject::Region {
            output: &output,
            region,
        };
        self.screenshot(subject, false);
    }

    /// Saves window `id` at its own size, as if nothing covered it.
    pub fn screenshot_window(&mut self, id: WindowId, cursor: bool) {
        let Some(window) = self.window(id) else {
            self.screenshot_not_taken("the window is gone");
            return;
        };
        if window.minimized {
            self.screenshot_not_taken("the window is minimized");
            return;
        }
        let Some(toplevel) = window.foreign_toplevel.clone() else {
            return;
        };
        self.screenshot(Subject::Toplevel(&toplevel), cursor);
    }

    fn screenshot(&mut self, subject: Subject<'_>, cursor: bool) {
        match self.capture_image(subject, cursor) {
            Ok(image) => self.save_screenshot(image),
            Err(err) => self.screenshot_failed(&err),
        }
    }

    fn save_screenshot(&self, image: Image) {
        let job = Job {
            image,
            taken: Local::now().naive_local(),
            directory: self.config.screenshot.directory.clone(),
        };
        if self.screenshots.jobs.send(job).is_err() {
            warn!("screenshot failed: its thread is gone");
        }
    }

    fn screenshot_failed(&self, err: &anyhow::Error) {
        warn!(?err, "screenshot failed");
        self.screenshot_not_taken(&err.to_string());
    }

    fn screenshot_not_taken(&self, reason: &str) {
        commands::run_with(
            NOTIFY_NOT_TAKEN,
            &self.child_env(),
            &[("REASON", reason)],
            || {},
        );
    }

    fn screenshot_saved(&mut self, saved: Saved) {
        set_data_device_selection(
            &self.display_handle,
            &self.seat,
            vec![PNG_MIME.to_string()],
            saved.png,
        );
        let child_env = self.child_env();
        match saved.path {
            Ok(path) => {
                info!(path = %path.display(), "screenshot saved");
                let path = path.to_string_lossy();
                self.screenshots.notifications.run_with(
                    NOTIFY_SAVED,
                    &child_env,
                    &[("SCREENSHOT", &path)],
                );
            }
            Err(err) => {
                warn!(?err, "screenshot not saved");
                commands::run(NOTIFY_NOT_SAVED, &child_env, || {});
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_keeps_the_pixels_and_is_opaque() {
        let image = Image {
            width: 2,
            height: 1,
            pixels: vec![200, 100, 50, 0, 1, 2, 3, 255],
        };
        let png = image.into_png().unwrap();
        let decoded = Pixmap::decode_png(&png).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (2, 1));
        assert_eq!(decoded.data(), [200, 100, 50, 255, 1, 2, 3, 255]);
    }

    #[test]
    fn crop_takes_the_rows_of_the_area() {
        let pixels: Vec<u8> = (0..4 * 3).flat_map(|i| [i; 4]).collect();
        let image = Image {
            width: 4,
            height: 3,
            pixels,
        };
        let cropped = image.crop(Rect::new(1, 1, 2, 2));
        assert_eq!((cropped.width, cropped.height), (2, 2));
        let expected: Vec<u8> = [5, 6, 9, 10].into_iter().flat_map(|i| [i; 4]).collect();
        assert_eq!(cropped.pixels, expected);
    }

    #[test]
    fn the_pointer_is_blended_in_where_it_is_inside() {
        let white = || Image {
            width: 3,
            height: 2,
            pixels: vec![255; 3 * 2 * 4],
        };
        // Opaque red, half transparent black, and nothing twice.
        let pointer = Image {
            width: 2,
            height: 2,
            pixels: [[255, 0, 0, 255], [0, 0, 0, 128], [0; 4], [0; 4]].concat(),
        };
        let drawn = |at| {
            let mut image = white();
            image.draw_over(&pointer, at);
            image.pixels.as_chunks::<4>().0.to_vec()
        };
        let (red, grey, white) = ([255, 0, 0, 255], [127, 127, 127, 255], [255; 4]);
        assert_eq!(drawn((1, 0)), [white, red, grey, white, white, white]);
        assert_eq!(drawn((-1, 1)), [white, white, white, grey, white, white]);
        assert_eq!(drawn((2, 1)), [white, white, white, white, white, red]);
        assert_eq!(drawn((0, -1)), [white; 6]);
        assert_eq!(drawn((5, 5)), [white; 6]);
    }

    #[test]
    fn an_empty_picture_is_an_error() {
        let image = Image {
            width: 0,
            height: 0,
            pixels: Vec::new(),
        };
        assert!(image.into_png().is_err());
    }
}
