//! Checksum files: small files beside a download that only carry the
//! checksum of another file (`image.iso.sha256`, `SHA256SUMS`, `*.md5`).
//! The quick view tells what they are and checks the files they name.
//!
//! The formats of the tools of the system, as they write them:
//!
//! - `sha256sum` and its siblings: `HASH  name` (`HASH *name` in binary
//!   mode), one line per file;
//! - the BSD form (`sha256sum --tag`, `shasum`): `SHA256 (name) = HASH`;
//! - a bare hash: the file it belongs to is named as the checksum file
//!   without its extension (`image.iso.sha256` -> `image.iso`).
//!
//! Which hash it is, says the name of the file (`.sha512`, `MD5SUMS`) or
//! the BSD tag, otherwise the length of the hash (64 hexadecimal digits:
//! SHA-256, the usual one, though BLAKE3 has as many: `.b3` says that).

use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use md5::Md5;
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};

/// A checksum file larger than this is no checksum file (one line per
/// file, a list of thousands of files is a few hundred kilobytes).
pub const MAX_FILE_SIZE: u64 = 1024 * 1024;

/// The hashes the tools of the system write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Algorithm {
    Md5,
    Sha1,
    Sha256,
    Sha512,
    Blake3,
}

impl Algorithm {
    /// As it is known, also as the tag of the BSD form.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Md5 => "MD5",
            Self::Sha1 => "SHA-1",
            Self::Sha256 => "SHA-256",
            Self::Sha512 => "SHA-512",
            Self::Blake3 => "BLAKE3",
        }
    }

    /// Hexadecimal digits of a hash.
    fn hex_len(self) -> usize {
        match self {
            Self::Md5 => 32,
            Self::Sha1 => 40,
            Self::Sha256 | Self::Blake3 => 64,
            Self::Sha512 => 128,
        }
    }

    /// From the name of the checksum file: its extension (`.sha256`,
    /// `.sha256sum`) or the whole name of a list (`SHA256SUMS`).
    fn of_file_name(name: &str) -> Option<Self> {
        let name = name.to_ascii_lowercase();
        let stem = name.strip_suffix(".txt").unwrap_or(&name);
        let word = stem.rsplit('.').next().unwrap_or(stem);
        let word = word.strip_suffix("sums").or_else(|| word.strip_suffix("sum")).unwrap_or(word);
        match word {
            "md5" => Some(Self::Md5),
            "sha1" => Some(Self::Sha1),
            "sha256" => Some(Self::Sha256),
            "sha512" => Some(Self::Sha512),
            "b3" | "blake3" => Some(Self::Blake3),
            _ => None,
        }
    }

    /// From the tag of the BSD form (`SHA256 (name) = ...`).
    fn of_tag(tag: &str) -> Option<Self> {
        match tag.to_ascii_uppercase().replace('-', "").as_str() {
            "MD5" => Some(Self::Md5),
            "SHA1" => Some(Self::Sha1),
            "SHA256" => Some(Self::Sha256),
            "SHA512" => Some(Self::Sha512),
            "BLAKE3" => Some(Self::Blake3),
            _ => None,
        }
    }

    /// From the length of a hash alone; 64 digits are SHA-256.
    fn of_length(len: usize) -> Option<Self> {
        match len {
            32 => Some(Self::Md5),
            40 => Some(Self::Sha1),
            64 => Some(Self::Sha256),
            128 => Some(Self::Sha512),
            _ => None,
        }
    }
}

/// One file named in a checksum file, with the hash it should have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub algorithm: Algorithm,
    /// Lowercase hexadecimal.
    pub expected: String,
    /// As written, relative to the directory of the checksum file.
    pub file: PathBuf,
}

/// Whether `name` is the name of a checksum file (`.sha256`, `.md5sum`,
/// `SHA256SUMS`, `CHECKSUMS`, ...), its content unread: Enter shows such a
/// file checked in the quick view rather than in an editor.
#[must_use]
pub fn is_checksum_file_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    Algorithm::of_file_name(name).is_some() || matches!(lower.strip_suffix(".txt").unwrap_or(&lower), "checksums" | "sums")
}

/// The files named in the checksum file at `path` with the content `text`;
/// `None` when it is no checksum file: an unknown name with a line of no
/// known form, or a hash of a length its algorithm does not have. Empty
/// lines and `#` comments are left out.
#[must_use]
pub fn parse(path: &Path, text: &str) -> Option<Vec<Entry>> {
    let name = path.file_name()?.to_string_lossy();
    let by_name = Algorithm::of_file_name(&name);
    let lines: Vec<&str> = text.lines().map(str::trim_end).filter(|line| !line.trim().is_empty() && !line.starts_with('#')).collect();
    // A bare hash belongs to the file named as this one without its extension.
    if let [line] = lines.as_slice()
        && is_hex(line.trim())
    {
        let hash = line.trim();
        // Only with an extension saying what it is: a file of one hex line
        // and any other name may be anything (a token, a key).
        let algorithm = by_name.filter(|algorithm| algorithm.hex_len() == hash.len())?;
        let file = Path::new(name.as_ref()).file_stem()?;
        return Some(vec![Entry { algorithm, expected: hash.to_ascii_lowercase(), file: PathBuf::from(file) }]);
    }
    let entries: Option<Vec<Entry>> = lines.iter().map(|line| parse_line(line, by_name)).collect();
    entries.filter(|entries| !entries.is_empty())
}

/// A line in the form of `sha256sum` or in the BSD form.
fn parse_line(line: &str, by_name: Option<Algorithm>) -> Option<Entry> {
    if let Some((tag, rest)) = line.split_once(" (")
        && let Some((file, hash)) = rest.rsplit_once(") = ")
    {
        let algorithm = Algorithm::of_tag(tag)?;
        return entry(algorithm, hash, file);
    }
    let (hash, rest) = line.split_once(' ')?;
    // Two spaces (text mode) or a space and `*` (binary mode).
    let file = rest.strip_prefix(' ').or_else(|| rest.strip_prefix('*'))?;
    let algorithm = by_name.or_else(|| Algorithm::of_length(hash.len()))?;
    entry(algorithm, hash, file)
}

fn entry(algorithm: Algorithm, hash: &str, file: &str) -> Option<Entry> {
    (is_hex(hash) && hash.len() == algorithm.hex_len() && !file.is_empty())
        .then(|| Entry { algorithm, expected: hash.to_ascii_lowercase(), file: PathBuf::from(file) })
}

fn is_hex(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// How a file came out of the check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The hash is as written.
    Matches,
    /// Another hash, this one (lowercase hexadecimal): the file is not the
    /// one the checksum is of (damaged, incomplete, changed).
    Differs(String),
    /// No such file beside the checksum file (a list of a whole mirror,
    /// one file of it downloaded).
    Missing,
    /// The file is there but cannot be read: the reason.
    Unreadable(String),
}

/// Checks the file of `entry` in `dir`, reading it in pieces; `read` is
/// told the bytes read so far. `None` when `cancel` was raised.
pub fn verify(dir: &Path, entry: &Entry, cancel: &AtomicBool, mut read: impl FnMut(u64)) -> Option<Outcome> {
    let path = dir.join(&entry.file);
    let mut file = match File::open(&path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Some(Outcome::Missing),
        Err(err) => return Some(Outcome::Unreadable(err.to_string())),
    };
    let mut hasher = Hasher::new(entry.algorithm);
    let mut buffer = vec![0; 1 << 20];
    let mut done = 0_u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let count = match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => count,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Some(Outcome::Unreadable(err.to_string())),
        };
        hasher.update(&buffer[..count]);
        done += count as u64;
        read(done);
    }
    let actual = hasher.finish();
    Some(if actual == entry.expected { Outcome::Matches } else { Outcome::Differs(actual) })
}

/// Where the file of `entry` is, for its size and whether it is there.
#[must_use]
pub fn file_of(dir: &Path, entry: &Entry) -> PathBuf {
    dir.join(&entry.file)
}

enum Hasher {
    Md5(Md5),
    Sha1(Sha1),
    Sha256(Sha256),
    Sha512(Sha512),
    Blake3(Box<blake3::Hasher>),
}

impl Hasher {
    fn new(algorithm: Algorithm) -> Self {
        match algorithm {
            Algorithm::Md5 => Self::Md5(Md5::new()),
            Algorithm::Sha1 => Self::Sha1(Sha1::new()),
            Algorithm::Sha256 => Self::Sha256(Sha256::new()),
            Algorithm::Sha512 => Self::Sha512(Sha512::new()),
            Algorithm::Blake3 => Self::Blake3(Box::new(blake3::Hasher::new())),
        }
    }

    fn update(&mut self, bytes: &[u8]) {
        match self {
            Self::Md5(hasher) => hasher.update(bytes),
            Self::Sha1(hasher) => hasher.update(bytes),
            Self::Sha256(hasher) => hasher.update(bytes),
            Self::Sha512(hasher) => hasher.update(bytes),
            Self::Blake3(hasher) => {
                hasher.update(bytes);
            }
        }
    }

    /// Lowercase hexadecimal.
    fn finish(self) -> String {
        let bytes: Vec<u8> = match self {
            Self::Md5(hasher) => hasher.finalize().to_vec(),
            Self::Sha1(hasher) => hasher.finalize().to_vec(),
            Self::Sha256(hasher) => hasher.finalize().to_vec(),
            Self::Sha512(hasher) => hasher.finalize().to_vec(),
            Self::Blake3(hasher) => hasher.finalize().as_bytes().to_vec(),
        };
        bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    const ABC_SHA256: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    const ABC_MD5: &str = "900150983cd24fb0d6963f7d28e17f72";

    fn entry(algorithm: Algorithm, expected: &str, file: &str) -> Entry {
        Entry { algorithm, expected: expected.to_owned(), file: PathBuf::from(file) }
    }

    #[test]
    fn the_forms_of_the_tools_are_read() {
        let text = format!("{ABC_SHA256}  image.iso\n{ABC_SHA256} *other.img\n");
        assert_eq!(
            parse(Path::new("SHA256SUMS"), &text),
            Some(vec![entry(Algorithm::Sha256, ABC_SHA256, "image.iso"), entry(Algorithm::Sha256, ABC_SHA256, "other.img")])
        );
        let bsd = format!("# made by shasum\nMD5 (a b.txt) = {}\n", ABC_MD5.to_uppercase());
        assert_eq!(parse(Path::new("list.txt"), &bsd), Some(vec![entry(Algorithm::Md5, ABC_MD5, "a b.txt")]));
        // A bare hash: the file without the extension of the checksum file.
        assert_eq!(
            parse(Path::new("/dl/image.iso.sha256"), &format!("{ABC_SHA256}\n")),
            Some(vec![entry(Algorithm::Sha256, ABC_SHA256, "image.iso")])
        );
        // No name says what it is: by the length; `.b3` says BLAKE3.
        assert_eq!(parse(Path::new("x.md5sum"), &format!("{ABC_MD5}  x")), Some(vec![entry(Algorithm::Md5, ABC_MD5, "x")]));
        assert_eq!(
            parse(Path::new("CHECKSUMS"), &format!("{ABC_SHA256}  x")),
            Some(vec![entry(Algorithm::Sha256, ABC_SHA256, "x")])
        );
        assert_eq!(parse(Path::new("x.b3"), &format!("{ABC_SHA256}  x")).unwrap()[0].algorithm, Algorithm::Blake3);
    }

    #[test]
    fn checksum_files_are_known_by_name() {
        for name in ["image.iso.sha256", "x.MD5", "x.md5sum", "SHA256SUMS", "sha512sums.txt", "CHECKSUMS", "x.b3"] {
            assert!(is_checksum_file_name(name), "{name}");
        }
        for name in ["image.iso", "notes.txt", "sha256.rs", "summary.pdf"] {
            assert!(!is_checksum_file_name(name), "{name}");
        }
    }

    #[test]
    fn other_files_are_no_checksum_files() {
        // Any text, a hash of the wrong length for its name, a bare hash
        // under a name saying nothing.
        assert_eq!(parse(Path::new("notes.txt"), "Hello world\n"), None);
        assert_eq!(parse(Path::new("x.sha256"), &format!("{ABC_MD5}  x")), None);
        assert_eq!(parse(Path::new("token.txt"), &format!("{ABC_MD5}\n")), None);
        assert_eq!(parse(Path::new("x.sha256"), "\n# nothing\n"), None);
        // One good line among others is not enough.
        assert_eq!(parse(Path::new("SHA256SUMS"), &format!("{ABC_SHA256}  a\nsomething else\n")), None);
    }

    #[test]
    fn files_are_checked() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("abc"), "abc").unwrap();
        fs::write(dir.path().join("abd"), "abd").unwrap();
        let cancel = AtomicBool::new(false);
        let check = |entry: &Entry| verify(dir.path(), entry, &cancel, |_| {});
        assert_eq!(check(&entry(Algorithm::Sha256, ABC_SHA256, "abc")), Some(Outcome::Matches));
        assert_eq!(check(&entry(Algorithm::Md5, ABC_MD5, "abc")), Some(Outcome::Matches));
        let abd = "a52d159f262b2c6ddb724a61840befc36eb30c88877a4030b65cbe86298449c9";
        assert_eq!(check(&entry(Algorithm::Sha256, ABC_SHA256, "abd")), Some(Outcome::Differs(abd.to_owned())));
        assert_eq!(check(&entry(Algorithm::Sha256, ABC_SHA256, "gone")), Some(Outcome::Missing));
        let sha1 = "a9993e364706816aba3e25717850c26c9cd0d89d";
        assert_eq!(check(&entry(Algorithm::Sha1, sha1, "abc")), Some(Outcome::Matches));
        let sha512 = "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f";
        assert_eq!(check(&entry(Algorithm::Sha512, sha512, "abc")), Some(Outcome::Matches));
        let blake3 = blake3::hash(b"abc").to_hex().to_string();
        assert_eq!(check(&entry(Algorithm::Blake3, &blake3, "abc")), Some(Outcome::Matches));
        cancel.store(true, Ordering::Relaxed);
        assert_eq!(check(&entry(Algorithm::Sha256, ABC_SHA256, "abc")), None);
    }
}
