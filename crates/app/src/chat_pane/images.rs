//! Thumbnails of chat images (transcript data and files on disk). Decoded `gpui::Image`s and
//! image sizes are cached, so a repaint does not copy or sniff megabytes again.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::{
    AnyElement, App, ImageSource, InteractiveElement as _, IntoElement, ObjectFit, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, StyledImage as _, Window, div, img, px,
};
use gpui_kit::Image;

use crate::chat::ChatImage;

use super::logic::image_format;
use super::rows::fit_width;

/// Most cached images; the cache is dropped when it grows past this.
const CACHE_MAX: usize = 64;

type Dims = Option<(u32, u32)>;

thread_local! {
    /// Keyed by the address of the transcript bytes; the entry keeps the `Arc` alive, so the
    /// address cannot be reused while it is cached.
    static DATA: RefCell<HashMap<usize, (Arc<[u8]>, Arc<Image>, Dims)>> = RefCell::new(HashMap::new());
    static PATH_DIMS: RefCell<HashMap<PathBuf, (u32, u32)>> = RefCell::new(HashMap::new());
}

fn dims_of(bytes: &[u8]) -> Dims {
    ::image::ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?.into_dimensions().ok()
}

fn path_dims(path: &Path) -> Dims {
    if let Some(d) = PATH_DIMS.with(|c| c.borrow().get(path).copied()) {
        return Some(d);
    }
    let d = ::image::ImageReader::open(path).ok()?.with_guessed_format().ok()?.into_dimensions().ok()?;
    PATH_DIMS.with(|c| {
        let mut c = c.borrow_mut();
        if c.len() >= CACHE_MAX {
            c.clear();
        }
        c.insert(path.to_path_buf(), d);
    });
    Some(d)
}

fn data_image(media_type: &str, bytes: &Arc<[u8]>) -> Option<(Arc<Image>, Dims)> {
    let key = Arc::as_ptr(bytes) as *const u8 as usize;
    if let Some(hit) = DATA.with(|c| c.borrow().get(&key).map(|e| (e.1.clone(), e.2))) {
        return Some(hit);
    }
    let format = image_format(media_type)?;
    let image = Arc::new(Image::from_bytes(format, bytes.to_vec()));
    let dims = dims_of(bytes);
    DATA.with(|c| {
        let mut c = c.borrow_mut();
        if c.len() >= CACHE_MAX {
            c.clear();
        }
        c.insert(key, (bytes.clone(), image.clone(), dims));
    });
    Some((image, dims))
}
/// What gpui draws for `image` plus its natural size. `None` for images that cannot be shown
/// (unknown format, a missing file).
pub fn image_source(image: &ChatImage) -> Option<(ImageSource, Dims)> {
    match image {
        ChatImage::Data { media_type, bytes } => {
            let (image, dims) = data_image(media_type, bytes)?;
            Some((ImageSource::Image(image), dims))
        }
        ChatImage::Path(path) => {
            if !path.is_file() {
                return None;
            }
            Some((ImageSource::from(path.clone()), path_dims(path)))
        }
    }
}

/// Natural size of an image file (cached).
pub fn file_dims(path: &Path) -> Dims {
    path_dims(path)
}

/// A rounded thumbnail at most `max_w` wide, aspect kept. `None` for images that cannot be
/// shown. Clicking it calls `on_open` (the lightbox).
pub fn thumbnail(
    image: &ChatImage,
    id: usize,
    max_w: f32,
    on_open: impl Fn(&mut Window, &mut App) + 'static,
) -> Option<AnyElement> {
    let (source, dims) = image_source(image)?;
    let (w, h) = fit_width(dims, max_w);
    Some(
        div()
            .id(("chat-img", id))
            .w(px(w))
            .h(px(h))
            .flex_shrink_0()
            .rounded(px(8.))
            .overflow_hidden()
            .cursor_pointer()
            .on_click(move |_, window, cx| on_open(window, cx))
            .child(img(source).size_full().object_fit(ObjectFit::Contain))
            .into_any_element(),
    )
}
