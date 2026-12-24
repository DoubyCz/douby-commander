//! Saving what another program drops on a panel that is not a file: the
//! data itself (a picture a web browser hands over) or an address to
//! download it from (through the system's libcurl).
//!
//! As [`ExtractOperation`](crate::ExtractOperation): the file is written
//! into a hidden temporary directory inside the target directory first,
//! then moved into place by [`TransferOperation`], with its questions
//! (file exists, rename) and progress. The temporary directory goes away
//! in any case, also when stopped.

use std::cell::{Cell, RefCell};
use std::fmt;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use curl::easy::Easy;
use dc_i18n::{fill, gettext, pgettext};

use crate::operation::{Aborted, Answer, Operation, OperationContext, Question};
use crate::target::Destination;
use crate::transfer::{TransferMode, TransferOperation, TransferOptions};

/// What is saved.
#[derive(Clone, PartialEq, Eq)]
pub enum DownloadSource {
    /// The content itself, with its media type when known.
    Data { bytes: Vec<u8>, content_type: Option<String> },
    /// An address to download. `image` when it is the source of a picture
    /// shown on a page: a web page coming in its place is refused (a
    /// server that serves its pictures only to its own pages). `referer`
    /// is the page it was dragged from, sent as a browser would.
    Url { url: String, image: bool, referer: Option<String> },
}

impl fmt::Debug for DownloadSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Data { bytes, content_type } => {
                f.debug_struct("Data").field("bytes", &bytes.len()).field("content_type", content_type).finish()
            }
            Self::Url { url, image, referer } => {
                f.debug_struct("Url").field("url", url).field("image", image).field("referer", referer).finish()
            }
        }
    }
}

#[derive(Debug)]
pub struct DownloadOperation {
    source: DownloadSource,
    /// The file name the source came with, if any; else one from the
    /// server or the address.
    name: Option<String>,
    destination: Destination,
    options: TransferOptions,
}

impl DownloadOperation {
    #[must_use]
    pub fn new(source: DownloadSource, name: Option<String>, destination: Destination, options: TransferOptions) -> Self {
        Self { source, name, destination, options }
    }

    /// Writes the data, retrying as long as the user asks to.
    fn save(&self, ctx: &OperationContext, bytes: &[u8], content_type: Option<&str>, temp: &Path) -> Result<String, Aborted> {
        let name = complete_name(self.name.as_deref().and_then(safe_name), content_type);
        let (dir, total) = (self.destination.dir.clone(), bytes.len() as u64);
        ctx.update_progress(|p| {
            p.by_bytes = true;
            p.total_files = Some(1);
            p.total_bytes = Some(total);
            p.file_total_bytes = Some(total);
            p.current = Some(PathBuf::from(&name));
            p.target = Some(dir);
        });
        let path = temp.join(&name);
        loop {
            let Err(err) = fs::write(&path, bytes) else { return Ok(name) };
            let text = fill(&gettext("Cannot write file {path}"), &[("path", &path.display())]);
            retry_or_abort(ctx, text, err.to_string())?;
        }
    }

    /// Downloads `url` into `temp`, retrying as long as the user asks to;
    /// the name of the file there.
    fn download(&self, ctx: &OperationContext, url: &str, image: bool, referer: Option<&str>, temp: &Path) -> Result<String, Aborted> {
        let partial = temp.join(".partial");
        loop {
            let fetched = match fetch(ctx, url, referer, &partial, &self.destination.dir) {
                Ok(fetched) => fetched,
                Err(FetchError::Stopped) => return Err(Aborted),
                Err(FetchError::Failed(detail)) => {
                    retry_or_abort(ctx, fill(&gettext("Cannot download {url}"), &[("url", &url)]), detail)?;
                    continue;
                }
            };
            let content_type = fetched.content_type.as_deref();
            if image && content_type.is_some_and(|kind| media_type(kind) == "text/html") {
                let text = fill(&gettext("The server sent a web page instead of the picture {url}"), &[("url", &url)]);
                return Err(fail(ctx, text, content_type.unwrap_or_default().to_owned()));
            }
            let name = self
                .name
                .as_deref()
                .and_then(safe_name)
                .or_else(|| fetched.disposition.as_deref().and_then(disposition_name))
                .or_else(|| fetched.effective_url.as_deref().and_then(name_from_url))
                .or_else(|| name_from_url(url));
            let name = complete_name(name, content_type);
            let path = temp.join(&name);
            return match fs::rename(&partial, &path) {
                Ok(()) => Ok(name),
                Err(err) => {
                    let text = fill(&gettext("Cannot write file {path}"), &[("path", &path.display())]);
                    Err(fail(ctx, text, err.to_string()))
                }
            };
        }
    }
}

impl Operation for DownloadOperation {
    fn description(&self) -> String {
        match self.source {
            DownloadSource::Data { .. } => gettext("Saving"),
            DownloadSource::Url { .. } => gettext("Downloading"),
        }
    }

    fn run(&mut self, ctx: &OperationContext) -> Result<(), Aborted> {
        let dir = self.destination.dir.clone();
        let _ = fs::create_dir_all(&dir);
        let temporary = tempfile::Builder::new().prefix(".douby-download-").tempdir_in(&dir).map_err(|err| {
            let text = fill(&gettext("Can not create directory {path}!"), &[("path", &dir.display())]);
            fail(ctx, text, err.to_string())
        })?;
        let name = match &self.source {
            DownloadSource::Data { bytes, content_type } => self.save(ctx, bytes, content_type.as_deref(), temporary.path())?,
            DownloadSource::Url { url, image, referer } => self.download(ctx, url, *image, referer.as_deref(), temporary.path())?,
        };
        // Into place, with everything copying does.
        let sources = vec![temporary.path().join(name)];
        let mut moving = TransferOperation::new(TransferMode::Move, sources, self.destination.clone(), self.options.clone());
        let result = moving.run(ctx);
        drop(temporary);
        result
    }
}

/// An error that ends the operation, told to the user first.
fn fail(ctx: &OperationContext, text: String, detail: String) -> Aborted {
    let question = Question::new(text, vec![Answer::Abort], Answer::Abort, Answer::Abort).with_detail(detail);
    // Stopped while asking ends it the same way.
    let _ = ctx.ask(question);
    Aborted
}

/// Asks whether to try again; `Err` unless the answer is Retry.
fn retry_or_abort(ctx: &OperationContext, text: String, detail: String) -> Result<(), Aborted> {
    let question = Question::new(text, vec![Answer::Retry, Answer::Abort], Answer::Retry, Answer::Abort).with_detail(detail);
    match ctx.ask(question)? {
        Answer::Retry => Ok(()),
        _ => Err(Aborted),
    }
}

/// What the server said about the file, of the last response (after
/// redirects).
#[derive(Debug, Default)]
struct Fetched {
    content_type: Option<String>,
    disposition: Option<String>,
    effective_url: Option<String>,
}

#[derive(Debug)]
enum FetchError {
    /// Stopped by the user.
    Stopped,
    /// Why it failed, from libcurl or the file system.
    Failed(String),
}

impl From<curl::Error> for FetchError {
    fn from(err: curl::Error) -> Self {
        Self::Failed(err.to_string())
    }
}

/// Downloads `url` into the file `path`, reporting the bytes as they come.
fn fetch(ctx: &OperationContext, url: &str, referer: Option<&str>, path: &Path, dir: &Path) -> Result<Fetched, FetchError> {
    let mut file = File::create(path).map_err(|err| FetchError::Failed(err.to_string()))?;
    let mut easy = Easy::new();
    easy.url(url)?;
    easy.follow_location(true)?;
    easy.max_redirections(10)?;
    // An error page of the server is not the file.
    easy.fail_on_error(true)?;
    easy.connect_timeout(Duration::from_secs(30))?;
    // Stalled for a minute: failed (the user may retry).
    easy.low_speed_limit(1)?;
    easy.low_speed_time(Duration::from_secs(60))?;
    easy.useragent(&format!("DoubyCommander/{}", env!("CARGO_PKG_VERSION")))?;
    if let Some(referer) = referer {
        easy.referer(referer)?;
    }
    easy.progress(true)?;

    let (url_shown, dir) = (PathBuf::from(url), dir.to_owned());
    ctx.update_progress(|p| {
        *p = crate::Progress {
            current: Some(url_shown),
            target: Some(dir),
            total_files: Some(1),
            by_bytes: true,
            ..crate::Progress::default()
        };
    });
    let disposition = RefCell::new(None);
    let written = Cell::new(0_u64);
    let write_error = RefCell::new(None);
    let stopped = Cell::new(false);
    let performed = {
        let mut transfer = easy.transfer();
        transfer.header_function(|line| {
            let line = String::from_utf8_lossy(line);
            let line = line.trim_end();
            if line.starts_with("HTTP/") {
                // A new response (after a redirect): its own headers.
                *disposition.borrow_mut() = None;
                ctx.update_progress(|p| {
                    p.total_bytes = None;
                    p.file_total_bytes = None;
                });
            } else if let Some((name, value)) = line.split_once(':') {
                let value = value.trim();
                if name.eq_ignore_ascii_case("content-length") {
                    let total = value.parse().ok();
                    ctx.update_progress(|p| {
                        p.total_bytes = total;
                        p.file_total_bytes = total;
                    });
                } else if name.eq_ignore_ascii_case("content-disposition") {
                    *disposition.borrow_mut() = Some(value.to_owned());
                }
            }
            true
        })?;
        transfer.write_function(|data| {
            if let Err(err) = file.write_all(data) {
                *write_error.borrow_mut() = Some(err);
                // Less than given: libcurl stops with a write error.
                return Ok(0);
            }
            let done = written.get() + data.len() as u64;
            written.set(done);
            ctx.update_progress(|p| {
                p.done_bytes = done;
                p.file_done_bytes = done;
            });
            Ok(data.len())
        })?;
        // Called also while nothing comes: pausing and stopping work then too.
        transfer.progress_function(|_, _, _, _| {
            let going = ctx.checkpoint().is_ok();
            stopped.set(!going);
            going
        })?;
        transfer.perform()
    };
    if stopped.get() {
        return Err(FetchError::Stopped);
    }
    if let Some(err) = write_error.take() {
        return Err(FetchError::Failed(err.to_string()));
    }
    performed?;
    file.flush().map_err(|err| FetchError::Failed(err.to_string()))?;
    ctx.update_progress(|p| p.done_files = 1);
    Ok(Fetched {
        content_type: easy.content_type()?.map(str::to_owned),
        disposition: disposition.take(),
        effective_url: easy.effective_url()?.map(str::to_owned),
    })
}

/// The media type without parameters, in lower case (`image/png`).
fn media_type(content_type: &str) -> String {
    content_type.split(';').next().unwrap_or_default().trim().to_ascii_lowercase()
}

/// The usual extension of a media type, for a name without one.
fn extension_of(content_type: &str) -> Option<&'static str> {
    Some(match media_type(content_type).as_str() {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/avif" => "avif",
        "image/svg+xml" => "svg",
        "image/bmp" => "bmp",
        "image/tiff" => "tif",
        "image/x-icon" | "image/vnd.microsoft.icon" => "ico",
        "text/html" => "html",
        "text/plain" => "txt",
        "application/pdf" => "pdf",
        "application/zip" => "zip",
        "application/json" => "json",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "audio/mpeg" => "mp3",
        "audio/ogg" => "ogg",
        _ => return None,
    })
}

/// `name`, or a general one; with the extension of `content_type` when it
/// has none.
fn complete_name(name: Option<String>, content_type: Option<&str>) -> String {
    let name = name.unwrap_or_else(|| pgettext("file name", "download"));
    match content_type.and_then(extension_of) {
        Some(extension) if Path::new(&name).extension().is_none() => format!("{name}.{extension}"),
        _ => name,
    }
}

/// A name that stays one file in the target directory: no directories in
/// it, not `.` or `..`, no control characters, at most 255 bytes.
fn safe_name(name: &str) -> Option<String> {
    let name: String = name.chars().filter(|c| !c.is_control()).map(|c| if c == '/' { '_' } else { c }).collect();
    let name = name.trim();
    if name.is_empty() || name == "." || name == ".." {
        return None;
    }
    let mut end = name.len().min(255);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    Some(name[..end].to_owned())
}

/// The last part of the path of `url`, decoded (`.../04.webp?x=1` gives
/// `04.webp`); `None` for an address without a path.
#[must_use]
pub fn name_from_url(url: &str) -> Option<String> {
    let (_, rest) = url.split_once("://")?;
    let path = rest.split(['?', '#']).next()?;
    let (_, path) = path.split_once('/')?;
    safe_name(&percent_decode(path.rsplit('/').next()?))
}

/// The file name of a `Content-Disposition` header: `filename*` (RFC 5987,
/// encoded) before `filename`.
fn disposition_name(value: &str) -> Option<String> {
    let parameter = |key: &str| {
        value.split(';').map(str::trim).find_map(|part| {
            let (name, value) = part.split_once('=')?;
            name.trim().eq_ignore_ascii_case(key).then(|| value.trim().trim_matches('"').to_owned())
        })
    };
    parameter("filename*")
        .and_then(|encoded| encoded.splitn(3, '\'').nth(2).map(percent_decode))
        .and_then(|name| safe_name(&name))
        .or_else(|| parameter("filename").and_then(|name| safe_name(&name)))
}

/// `%xx` to bytes, read as UTF-8.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let hex = bytes.get(index + 1..index + 3).and_then(|hex| std::str::from_utf8(hex).ok()).and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match (bytes[index], hex) {
            (b'%', Some(byte)) => {
                decoded.push(byte);
                index += 3;
            }
            (byte, _) => {
                decoded.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_addresses() {
        assert_eq!(name_from_url("https://example.org/h/abc;x=1/04.webp?v=2#top").as_deref(), Some("04.webp"));
        assert_eq!(name_from_url("https://example.org/a/M%C3%A1j%20foto.jpg").as_deref(), Some("Máj foto.jpg"));
        assert_eq!(name_from_url("https://example.org/"), None);
        assert_eq!(name_from_url("https://example.org"), None);
        assert_eq!(name_from_url("https://example.org/a/.."), None);
        assert_eq!(name_from_url("https://example.org/a%2Fb"), Some("a_b".to_owned()));
    }

    #[test]
    fn names_from_content_disposition() {
        assert_eq!(disposition_name("attachment; filename=\"a b.png\"").as_deref(), Some("a b.png"));
        assert_eq!(disposition_name("attachment; filename=x.png; filename*=UTF-8''%C4%8Daj.png").as_deref(), Some("čaj.png"));
        assert_eq!(disposition_name("inline"), None);
        assert_eq!(disposition_name("attachment; filename=\"../../etc/passwd\"").as_deref(), Some(".._.._etc_passwd"));
    }

    #[test]
    fn extension_from_the_media_type() {
        assert_eq!(complete_name(Some("04".into()), Some("image/webp")), "04.webp");
        assert_eq!(complete_name(Some("04.webp".into()), Some("image/png")), "04.webp");
        assert_eq!(complete_name(Some("x".into()), Some("application/x-unknown")), "x");
        assert_eq!(complete_name(Some("pic".into()), Some("image/JPEG; charset=binary")), "pic.jpg");
    }

    #[test]
    fn safe_names() {
        assert_eq!(safe_name(" a\nb "), Some("ab".to_owned()));
        assert_eq!(safe_name("."), None);
        assert_eq!(safe_name("..").as_deref(), None);
        let long = "č".repeat(200);
        let cut = safe_name(&long).unwrap();
        assert!(cut.len() <= 255 && cut.chars().all(|c| c == 'č'));
    }

    #[test]
    fn data_into_place_asking_when_the_file_exists() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("04.webp"), b"old").unwrap();
        let ctx = OperationContext::with_answerer(|question| {
            assert!(question.text.starts_with("Overwrite:"), "{}", question.text);
            Answer::Overwrite
        });
        let source = DownloadSource::Data { bytes: b"RIFF".to_vec(), content_type: None };
        let destination = Destination { dir: tmp.path().to_owned(), mask: None };
        DownloadOperation::new(source, Some("04.webp".into()), destination, TransferOptions::default()).run(&ctx).unwrap();
        assert_eq!(fs::read(tmp.path().join("04.webp")).unwrap(), b"RIFF");
        let left: Vec<_> = fs::read_dir(tmp.path()).unwrap().filter_map(Result::ok).map(|entry| entry.file_name()).collect();
        assert_eq!(left.len(), 1, "no temporary directory left: {left:?}");
    }

    #[test]
    fn a_local_address_is_downloaded() {
        let tmp = tempfile::tempdir().unwrap();
        let source_file = tmp.path().join("source.txt");
        fs::write(&source_file, b"hello").unwrap();
        let out = tmp.path().join("out");
        fs::create_dir(&out).unwrap();
        let ctx = OperationContext::with_answerer(|question| panic!("nothing to ask: {question:?}"));
        let url = format!("file://{}", source_file.display());
        let source = DownloadSource::Url { url, image: false, referer: None };
        let destination = Destination { dir: out.clone(), mask: None };
        DownloadOperation::new(source, None, destination, TransferOptions::default()).run(&ctx).unwrap();
        assert_eq!(fs::read(out.join("source.txt")).unwrap(), b"hello");
    }
}
