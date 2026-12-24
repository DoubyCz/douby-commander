//! What is dropped on a panel: files (of this program or another one), or
//! what a web browser hands over, the data of a picture with its name or
//! only its address.
//!
//! A drop offers its content in several formats at once; the best one is
//! taken. Files as `text/uri-list` (the desktop's standard, [`gdk::FileList`])
//! first; then the data itself (Firefox: `application/octet-stream;name=...`
//! with the bytes of the picture, other programs `image/*`); then the
//! address of the picture in `text/html` (`<img src>`), to be downloaded;
//! last the address of a link (`text/uri-list` or `text/x-moz-url` with a
//! web address).

use std::path::PathBuf;
use std::rc::Rc;

use dc_ops::{DownloadSource, name_from_url};
use gtk::prelude::*;
use gtk::{gdk, gio, glib};

use crate::panel_view::{DropMode, drop_action, drop_mode, pointless_drop};

/// What a drop brought.
#[derive(Debug)]
pub enum Incoming {
    /// Local files, copied or moved as F5 or F6.
    Files(Vec<PathBuf>),
    /// To be saved: the data, or an address to download from, with the
    /// file name it came with.
    Download { source: DownloadSource, name: Option<String> },
}

const URI_LIST: &str = "text/uri-list";
const MOZ_URL: &str = "text/x-moz-url";
const HTML: &str = "text/html";
/// Firefox: the bytes of a dragged picture, its file name in the type.
const NAMED_DATA: &str = "application/octet-stream;name=";

/// Whether `formats` hold anything [`read`] can take.
fn takes(formats: &gdk::ContentFormats) -> bool {
    formats.clone().union_deserialize_types().contains_type(gdk::FileList::static_type())
        || formats.mime_types().iter().any(|mime| {
            let mime = mime.as_str();
            mime.starts_with(NAMED_DATA) || mime.starts_with("image/") || [URI_LIST, MOZ_URL, HTML].contains(&mime)
        })
}

/// A web address (`http`, `https`): nothing else is downloaded.
fn is_web(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

/// The best of what `drop` offers, see the module; `None` when nothing of
/// it can be taken.
async fn read(drop: &gdk::Drop) -> Option<Incoming> {
    let formats = drop.formats();
    let mimes: Vec<String> = formats.mime_types().iter().map(ToString::to_string).collect();
    let has = |mime: &str| mimes.iter().any(|offered| offered == mime);

    let mut links = Vec::new();
    if formats.clone().union_deserialize_types().contains_type(gdk::FileList::static_type())
        && let Ok(value) = drop.read_value_future(gdk::FileList::static_type(), glib::Priority::DEFAULT).await
        && let Ok(files) = value.get::<gdk::FileList>()
    {
        let files = files.files();
        let paths: Vec<PathBuf> = files.iter().filter_map(gio::prelude::FileExt::path).collect();
        if !paths.is_empty() {
            return Some(Incoming::Files(paths));
        }
        links.extend(files.iter().map(gio::prelude::FileExt::uri).map(String::from).filter(|uri| is_web(uri)));
    }
    // The page the drag came from (Firefox), or the link dragged.
    let page = if has(MOZ_URL) { read_text(drop, MOZ_URL).await.and_then(|text| first_web_line(&text)) } else { None };
    let picture = if has(HTML) { read_text(drop, HTML).await.and_then(|html| image_source(&html)) } else { None };

    if let Some(mime) = mimes.iter().find(|mime| mime.starts_with(NAMED_DATA)) {
        let name = mime[NAMED_DATA.len()..].trim_matches('"').to_owned();
        let bytes = read_bytes(drop, mime).await?;
        return Some(Incoming::Download { source: DownloadSource::Data { bytes, content_type: None }, name: Some(name) });
    }
    if let Some(mime) = mimes.iter().find(|mime| mime.starts_with("image/")) {
        // The name of the picture without its extension: the data may be
        // in another format than the file on the server.
        let name = picture.as_deref().and_then(name_from_url).map(|name| match name.rsplit_once('.') {
            Some((stem, _)) if !stem.is_empty() => stem.to_owned(),
            _ => name,
        });
        let bytes = read_bytes(drop, mime).await?;
        return Some(Incoming::Download { source: DownloadSource::Data { bytes, content_type: Some(mime.clone()) }, name });
    }
    if let Some(url) = picture {
        return Some(Incoming::Download { source: DownloadSource::Url { url, image: true, referer: page }, name: None });
    }
    if links.is_empty() && has(URI_LIST) {
        links.extend(read_text(drop, URI_LIST).await.and_then(|text| first_web_line(&text)));
    }
    let url = links.into_iter().next().or(page)?;
    Some(Incoming::Download { source: DownloadSource::Url { url, image: false, referer: None }, name: None })
}

/// All the bytes of `mime` from `drop`.
async fn read_bytes(drop: &gdk::Drop, mime: &str) -> Option<Vec<u8>> {
    let (stream, _) = drop.read_future(&[mime], glib::Priority::DEFAULT).await.ok()?;
    let mut data = Vec::new();
    loop {
        let chunk = stream.read_bytes_future(64 * 1024, glib::Priority::DEFAULT).await.ok()?;
        if chunk.is_empty() {
            return Some(data);
        }
        data.extend_from_slice(&chunk);
    }
}

/// A text of `drop`: UTF-8, or UTF-16 (older Firefox gives
/// `text/x-moz-url` so).
async fn read_text(drop: &gdk::Drop, mime: &str) -> Option<String> {
    let bytes = read_bytes(drop, mime).await?;
    let utf16 = bytes.len() >= 2 && bytes.len() % 2 == 0 && bytes.iter().skip(1).step_by(2).all(|&byte| byte == 0);
    Some(if utf16 {
        let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|&pair| u16::from_le_bytes(pair)).collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(&bytes).into_owned()
    })
}

/// The first web address of a list of lines (`text/uri-list` has comments
/// starting with `#`, `text/x-moz-url` the title on the second line).
fn first_web_line(text: &str) -> Option<String> {
    text.lines().map(|line| line.trim().trim_end_matches('\0')).find(|line| is_web(line)).map(str::to_owned)
}

/// The web address of the first picture of `html` (`<img src="...">`).
fn image_source(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let tag = lower.find("<img")?;
    let end = lower[tag..].find('>').map_or(lower.len(), |end| tag + end);
    let attribute = tag + lower[tag..end].find(" src=").or_else(|| lower[tag..end].find("\tsrc="))? + 5;
    let value = &html[attribute..end];
    let url = match value.chars().next()? {
        quote @ ('"' | '\'') => value[1..].split(quote).next()?,
        _ => value.split(char::is_whitespace).next()?,
    };
    let url = url.replace("&amp;", "&");
    is_web(&url).then_some(url)
}

/// The action the drop ends with: copying when the source allows it
/// (whatever happens to the files is done by us, not by the source).
fn finish_action(drop: &gdk::Drop) -> gdk::DragAction {
    let actions = drop.actions();
    if actions.contains(gdk::DragAction::COPY) { gdk::DragAction::COPY } else { actions & gdk::DragAction::MOVE }
}

/// Called with what was dropped, the directory it goes into, the mode of
/// the keys held, the drop target and where in its widget it fell.
pub type Dropped = dyn Fn(Incoming, PathBuf, DropMode, &gtk::DropTargetAsync, f64, f64);

/// A drop target taking what [`read`] can read. `dir` is where a drop
/// would go now (`None`: not taken here), `highlight` shows it is over.
pub fn drop_target(
    dir: impl Fn() -> Option<PathBuf> + 'static,
    highlight: impl Fn(bool) + 'static,
    dropped: impl Fn(Incoming, PathBuf, DropMode, &gtk::DropTargetAsync, f64, f64) + 'static,
) -> gtk::DropTargetAsync {
    let target = gtk::DropTargetAsync::new(None, gdk::DragAction::COPY | gdk::DragAction::MOVE);
    let dir = Rc::new(dir);
    let accept_dir = Rc::clone(&dir);
    target.connect_accept(move |_, drop| takes(&drop.formats()) && accept_dir().is_some_and(|dir| !pointless_drop(drop, &dir)));
    let highlight = Rc::new(highlight);
    let entered = Rc::clone(&highlight);
    target.connect_drag_enter(move |target, drop, _, _| {
        entered(true);
        drop_action(target, drop)
    });
    target.connect_drag_motion(|target, drop, _, _| drop_action(target, drop));
    let left = Rc::clone(&highlight);
    target.connect_drag_leave(move |_, _| left(false));
    let dropped: Rc<Dropped> = Rc::new(dropped);
    target.connect_drop(move |target, drop, x, y| {
        highlight(false);
        let Some(dir) = dir() else { return false };
        // Known only now: the keys are gone once the data is read.
        let mode = drop_mode(target, drop);
        let (target, drop, dropped) = (target.clone(), drop.clone(), Rc::clone(&dropped));
        glib::spawn_future_local(async move {
            let action = match read(&drop).await {
                Some(incoming) => {
                    // Before the drop ends: the drag of a panel is still
                    // on, the panel is known as its source.
                    dropped(incoming, dir, mode, &target, x, y);
                    finish_action(&drop)
                }
                None => gdk::DragAction::empty(),
            };
            drop.finish(action);
        });
        true
    });
    target
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picture_address_from_html() {
        let html = r#"<img id="img" src="https://h.example.net/h/abc/keystamp=1;x=2/04.webp" style="height: 1px">"#;
        assert_eq!(image_source(html).as_deref(), Some("https://h.example.net/h/abc/keystamp=1;x=2/04.webp"));
        assert_eq!(image_source("<IMG SRC='http://a.example/b.png?x=1&amp;y=2'>").as_deref(), Some("http://a.example/b.png?x=1&y=2"));
        assert_eq!(image_source("<img src=http://a.example/c.gif alt=x>").as_deref(), Some("http://a.example/c.gif"));
        assert_eq!(image_source(r#"<img src="data:image/png;base64,AAAA">"#), None);
        assert_eq!(image_source(r#"<a href="https://a.example/">x</a>"#), None);
    }

    #[test]
    fn web_lines() {
        assert_eq!(first_web_line("# comment\r\nfile:///x\r\nhttps://a.example/x\r\n").as_deref(), Some("https://a.example/x"));
        assert_eq!(first_web_line("https://a.example/page\nTitle").as_deref(), Some("https://a.example/page"));
        assert_eq!(first_web_line("file:///home/x"), None);
    }
}
