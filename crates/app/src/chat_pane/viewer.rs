//! Full-window image viewer (lightbox) of the chat. Pure helpers first (navigation, texts, sizes,
//! temp-file names), then the `ChatPane` methods and the overlay element.

use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName as Ic;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Icon, Sizable as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, ClickEvent, Context, InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton,
    ObjectFit, ParentElement as _, Styled as _, StyledImage as _, Window, anchored, deferred, div, img, point, px,
    rgb, rgba,
};

use crate::chat::ChatImage;
use crate::i18n::{Language, Tr, tr};

use super::ChatPane;
use super::images::image_source;

/// Margin kept clear around the image.
const MARGIN: f32 = 48.;
/// Height of the top bar.
const BAR_H: f32 = 44.;

/// The open viewer: the images of one message (or the composer) and the shown one.
pub struct Viewer {
    pub images: Vec<ChatImage>,
    pub index: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewerKey {
    Close,
    Prev,
    Next,
}

/// What a key does while the viewer is open.
pub fn viewer_key(key: &str) -> Option<ViewerKey> {
    match key {
        "escape" => Some(ViewerKey::Close),
        "left" => Some(ViewerKey::Prev),
        "right" => Some(ViewerKey::Next),
        _ => None,
    }
}

/// `current` moved by `delta` in a list of `len`, wrapping around. 0 for an empty list.
pub fn step_index(len: usize, current: usize, delta: i32) -> usize {
    if len == 0 {
        return 0;
    }
    let len_i = len as i64;
    (current as i64 + delta as i64).rem_euclid(len_i) as usize
}

/// "2 / 5"; nothing for a single image.
pub fn position_text(index: usize, len: usize) -> Option<String> {
    (len > 1).then(|| format!("{} / {len}", index + 1))
}

/// "1920×1080"; nothing when the size is unknown.
pub fn size_text(dims: Option<(u32, u32)>) -> Option<String> {
    dims.filter(|&(w, h)| w > 0 && h > 0).map(|(w, h)| format!("{w}\u{d7}{h}"))
}

/// The file name for an image on disk, "<label> N" (N is 1-based) for pasted data.
pub fn title_text(path: Option<&Path>, index: usize, label: &str) -> String {
    path.and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| format!("{label} {}", index + 1))
}

/// File extension for a media type; unknown types fall back to png.
pub fn extension_for(media_type: &str) -> &'static str {
    match media_type.trim().to_ascii_lowercase().as_str() {
        "image/jpeg" | "image/jpg" => "jpeg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => "png",
    }
}

/// FNV-1a: stable across runs and platforms (unlike `DefaultHasher`).
fn content_hash(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in bytes {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// Name of the temp file an image is exported to: the same content gets the same name.
pub fn temp_file_name(bytes: &[u8], media_type: &str) -> String {
    format!("{:016x}.{}", content_hash(bytes), extension_for(media_type))
}

/// Writes `bytes` once into `dir` (created if needed) and returns the file.
pub fn export_image(dir: &Path, bytes: &[u8], media_type: &str) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(temp_file_name(bytes, media_type));
    let same = std::fs::metadata(&path).is_ok_and(|m| m.len() == bytes.len() as u64);
    if !same {
        std::fs::write(&path, bytes)?;
    }
    Ok(path)
}

/// The directory pasted chat images are exported to for the system viewer.
pub fn export_dir() -> PathBuf {
    std::env::temp_dir().join("sich-chat-images")
}

/// Size to draw an image of natural size `natural` in `max_w` x `max_h`: aspect kept, never
/// upscaled. Unknown or zero size fills the box (the image is drawn with `Contain`).
pub fn fit_within(natural: Option<(u32, u32)>, max_w: f32, max_h: f32) -> (f32, f32) {
    let (max_w, max_h) = (max_w.max(1.), max_h.max(1.));
    match natural {
        Some((w, h)) if w > 0 && h > 0 => {
            let (w, h) = (w as f32, h as f32);
            let scale = (max_w / w).min(max_h / h).min(1.);
            ((w * scale).max(1.), (h * scale).max(1.))
        }
        _ => (max_w, max_h),
    }
}

/// Height of an image attachment chip above the composer.
pub const ATTACHMENT_H: f32 = 96.;
const ATTACHMENT_MIN_W: f32 = 64.;
const ATTACHMENT_MAX_W: f32 = 180.;

/// Width of an image chip: the aspect ratio at `ATTACHMENT_H`, clamped to 64..=180. Square when
/// the size is unknown.
pub fn attachment_chip_width(natural: Option<(u32, u32)>) -> f32 {
    match natural {
        Some((w, h)) if w > 0 && h > 0 => {
            (ATTACHMENT_H * w as f32 / h as f32).clamp(ATTACHMENT_MIN_W, ATTACHMENT_MAX_W)
        }
        _ => ATTACHMENT_H,
    }
}

impl ChatPane {
    /// Opens the viewer on `images[index]` and takes the keyboard focus.
    pub(super) fn open_viewer(&mut self, images: Vec<ChatImage>, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if images.is_empty() {
            return;
        }
        let index = index.min(images.len() - 1);
        self.viewer = Some(Viewer { images, index });
        self.viewer_focus.focus(window, cx);
        cx.notify();
    }

    fn close_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.viewer.take().is_some() {
            self.focus_composer(window, cx);
            cx.notify();
        }
    }

    fn step_viewer(&mut self, delta: i32, cx: &mut Context<Self>) {
        if let Some(v) = &mut self.viewer {
            v.index = step_index(v.images.len(), v.index, delta);
            cx.notify();
        }
    }

    fn open_in_system_viewer(&self) {
        let Some(v) = &self.viewer else { return };
        match v.images.get(v.index) {
            Some(ChatImage::Path(path)) => crate::os::open_default(path),
            Some(ChatImage::Data { media_type, bytes }) => match export_image(&export_dir(), bytes, media_type) {
                Ok(path) => crate::os::open_default(&path),
                Err(e) => tracing::warn!("cannot export the chat image: {e}"),
            },
            None => {}
        }
    }

    fn on_viewer_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match viewer_key(event.keystroke.key.as_str()) {
            Some(ViewerKey::Close) => self.close_viewer(window, cx),
            Some(ViewerKey::Prev) => self.step_viewer(-1, cx),
            Some(ViewerKey::Next) => self.step_viewer(1, cx),
            None => {}
        }
        // Nothing typed while the viewer is open reaches the terminal or the composer.
        cx.stop_propagation();
    }

    /// The overlay over the whole window, `None` while the viewer is closed.
    pub(super) fn render_viewer(&self, lang: Language, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let viewer = self.viewer.as_ref()?;
        let image = viewer.images.get(viewer.index)?;
        let size = window.bounds().size;
        let (vw, vh) = (f32::from(size.width), f32::from(size.height));
        let white = rgb(0xffffff);
        let (source, dims) = match image_source(image) {
            Some((s, d)) => (Some(s), d),
            None => (None, None),
        };
        let (fw, fh) = fit_within(dims, vw - 2. * MARGIN, vh - 2. * MARGIN);
        let path = match image {
            ChatImage::Path(p) => Some(p.as_path()),
            ChatImage::Data { .. } => None,
        };
        let title = title_text(path, viewer.index, tr(lang, Tr::ChatImageName));
        let len = viewer.images.len();
        let meta: Vec<String> =
            [size_text(dims), position_text(viewer.index, len)].into_iter().flatten().collect();
        let nav = |id: &'static str, icon: Ic, tip: Tr, delta: i32, cx: &mut Context<Self>| {
            Button::new(id)
                .ghost()
                .icon(Icon::new(icon).size(px(24.)).text_color(white))
                .tooltip(tr(lang, tip))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.step_viewer(delta, cx)))
        };
        let arrow = |left: bool, button: Button| {
            let base = div().absolute().top(px(vh / 2. - 20.)).on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
            if left { base.left(px(8.)) } else { base.right(px(8.)) }.child(button)
        };
        let bar = h_flex()
            .absolute()
            .top_0()
            .left_0()
            .w_full()
            .h(px(BAR_H))
            .px_4()
            .gap_3()
            .items_center()
            .bg(rgba(0x00000066))
            .text_color(white)
            .text_size(px(13.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(div().min_w_0().truncate().child(title))
            .children(meta.into_iter().map(|m| div().flex_shrink_0().text_color(rgba(0xffffffb3)).child(m)))
            .child(div().flex_1())
            .child(
                Button::new("chat-viewer-open")
                    .ghost()
                    .small()
                    .icon(Icon::new(Ic::ExternalLink).size(px(16.)).text_color(white))
                    .tooltip(tr(lang, Tr::ChatOpenInViewer))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, _| this.open_in_system_viewer())),
            )
            .child(
                Button::new("chat-viewer-close")
                    .ghost()
                    .small()
                    .icon(Icon::new(Ic::Close).size(px(16.)).text_color(white))
                    .tooltip(tr(lang, Tr::ChatCloseViewer))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.close_viewer(window, cx))),
            );
        let picture = match source {
            Some(source) => img(source).size_full().object_fit(ObjectFit::Contain).into_any_element(),
            None => Icon::new(Ic::ImageOff).size(px(48.)).text_color(rgba(0xffffff80)).into_any_element(),
        };
        let overlay = div()
            .id("chat-viewer")
            .track_focus(&self.viewer_focus)
            .occlude()
            .relative()
            .w(size.width)
            .h(size.height)
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x000000d9))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| this.on_viewer_key(event, window, cx)))
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| this.close_viewer(window, cx)))
            .child(
                div()
                    .w(px(fw))
                    .h(px(fh))
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(picture),
            )
            .child(bar)
            .when(len > 1, |el| {
                el.child(arrow(true, nav("chat-viewer-prev", Ic::ChevronLeft, Tr::ChatPrevImage, -1, cx)))
                    .child(arrow(false, nav("chat-viewer-next", Ic::ChevronRight, Tr::ChatNextImage, 1, cx)))
            });
        Some(deferred(anchored().position(point(px(0.), px(0.))).child(overlay)).with_priority(10).into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_wraps_both_ways() {
        assert_eq!(step_index(3, 0, 1), 1);
        assert_eq!(step_index(3, 2, 1), 0);
        assert_eq!(step_index(3, 0, -1), 2);
        assert_eq!(step_index(3, 1, -1), 0);
    }

    #[test]
    fn step_in_one_image_list_stays() {
        assert_eq!(step_index(1, 0, 1), 0);
        assert_eq!(step_index(1, 0, -1), 0);
    }

    #[test]
    fn step_in_empty_list_is_zero() {
        assert_eq!(step_index(0, 0, 1), 0);
        assert_eq!(step_index(0, 5, -1), 0);
    }

    #[test]
    fn step_handles_big_deltas() {
        assert_eq!(step_index(4, 1, 9), 2);
        assert_eq!(step_index(4, 1, -9), 0);
    }

    #[test]
    fn keys_map_to_actions() {
        assert_eq!(viewer_key("escape"), Some(ViewerKey::Close));
        assert_eq!(viewer_key("left"), Some(ViewerKey::Prev));
        assert_eq!(viewer_key("right"), Some(ViewerKey::Next));
        assert_eq!(viewer_key("a"), None);
        assert_eq!(viewer_key("enter"), None);
    }

    #[test]
    fn position_only_with_several_images() {
        assert_eq!(position_text(0, 1), None);
        assert_eq!(position_text(0, 0), None);
        assert_eq!(position_text(1, 5).as_deref(), Some("2 / 5"));
        assert_eq!(position_text(4, 5).as_deref(), Some("5 / 5"));
    }

    #[test]
    fn size_text_formats_and_hides_unknown() {
        assert_eq!(size_text(Some((1920, 1080))).as_deref(), Some("1920\u{d7}1080"));
        assert_eq!(size_text(None), None);
        assert_eq!(size_text(Some((0, 10))), None);
        assert_eq!(size_text(Some((10, 0))), None);
    }

    #[test]
    fn title_uses_file_name_or_numbered_label() {
        assert_eq!(title_text(Some(Path::new("/a/b/shot.png")), 3, "image"), "shot.png");
        assert_eq!(title_text(None, 0, "image"), "image 1");
        assert_eq!(title_text(None, 2, "зображення"), "зображення 3");
        // A path without a file name falls back to the label.
        assert_eq!(title_text(Some(Path::new("/")), 1, "image"), "image 2");
    }

    #[test]
    fn extension_maps_known_types_and_defaults_to_png() {
        assert_eq!(extension_for("image/png"), "png");
        assert_eq!(extension_for("image/jpeg"), "jpeg");
        assert_eq!(extension_for("IMAGE/JPG"), "jpeg");
        assert_eq!(extension_for("image/gif"), "gif");
        assert_eq!(extension_for(" image/webp "), "webp");
        assert_eq!(extension_for("image/tiff"), "png");
        assert_eq!(extension_for(""), "png");
    }

    #[test]
    fn temp_name_depends_on_content_and_type() {
        let a = temp_file_name(b"abc", "image/png");
        assert_eq!(a, temp_file_name(b"abc", "image/png"));
        assert_ne!(a, temp_file_name(b"abd", "image/png"));
        assert!(a.ends_with(".png"));
        assert!(temp_file_name(b"abc", "image/webp").ends_with(".webp"));
        assert!(temp_file_name(b"abc", "x/unknown").ends_with(".png"));
        assert_eq!(a.len(), 16 + 4);
        // Empty content still gets a valid name.
        assert!(temp_file_name(b"", "image/gif").ends_with(".gif"));
    }

    #[test]
    fn export_writes_once_and_reuses_the_file() {
        let dir = std::env::temp_dir().join(format!("sich-viewer-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let first = export_image(&dir, b"hello", "image/png").unwrap();
        assert_eq!(std::fs::read(&first).unwrap(), b"hello");
        let second = export_image(&dir, b"hello", "image/png").unwrap();
        assert_eq!(first, second);
        let other = export_image(&dir, b"hello!", "image/jpeg").unwrap();
        assert_ne!(first, other);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fit_does_not_upscale() {
        assert_eq!(fit_within(Some((100, 50)), 800., 600.), (100., 50.));
    }

    #[test]
    fn fit_scales_down_keeping_aspect() {
        assert_eq!(fit_within(Some((1600, 800)), 800., 600.), (800., 400.));
        assert_eq!(fit_within(Some((800, 1600)), 800., 400.), (200., 400.));
    }

    #[test]
    fn fit_unknown_or_zero_size_fills_the_box() {
        assert_eq!(fit_within(None, 300., 200.), (300., 200.));
        assert_eq!(fit_within(Some((0, 0)), 300., 200.), (300., 200.));
        assert_eq!(fit_within(Some((10, 0)), 300., 200.), (300., 200.));
    }

    #[test]
    fn fit_survives_a_tiny_box() {
        let (w, h) = fit_within(Some((1000, 1000)), 0., -5.);
        assert!(w >= 1. && h >= 1.);
    }

    #[test]
    fn chip_width_follows_aspect_and_clamps() {
        assert_eq!(attachment_chip_width(Some((100, 96))), 100.);
        assert_eq!(attachment_chip_width(Some((1000, 100))), 180.);
        assert_eq!(attachment_chip_width(Some((10, 1000))), 64.);
        assert_eq!(attachment_chip_width(None), 96.);
        assert_eq!(attachment_chip_width(Some((0, 5))), 96.);
        assert_eq!(attachment_chip_width(Some((5, 0))), 96.);
    }
}
