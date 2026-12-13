//! What takes the space inside a directory, for its map in the quick view
//! (as `SpaceMonger` drew it): a tree of sizes, and the rectangles of a
//! squarified treemap (Bruls, Huizing, van Wijk) for it.
//!
//! The scan stays on the file system of the directory (as `du -x`: the
//! root does not walk into the NAS or `/proc`), does not follow links and
//! counts the sizes of the files (as the panels show them). Small items of
//! a directory are taken together into one ("N small files"), so a tree of
//! millions of files stays small in memory and on the map.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// A directory keeps at most this many items of its own on the map...
const MAX_CHILDREN: usize = 200;
/// ...and none smaller than this part of it (1/2000): the rest are one.
const MIN_SHARE: u64 = 2000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    File,
    Directory,
    /// Items too small to show each, taken together: how many.
    Rest(u64),
}

/// An item and the space it takes, a directory with what is in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub name: String,
    pub size: u64,
    pub kind: Kind,
    /// Largest first.
    pub children: Vec<Node>,
}

impl Node {
    #[must_use]
    pub fn is_directory(&self) -> bool {
        self.kind == Kind::Directory
    }
}

/// How far a scan got, read by the GUI while it runs.
#[derive(Debug, Default)]
pub struct Progress {
    pub files: AtomicU64,
    pub bytes: AtomicU64,
}

/// Scans the directory `root`, telling `found` each item right under it
/// as soon as it is done (the map grows while the scan goes on). `known`,
/// an item of it scanned before (the map of a subdirectory, grown to its
/// parent), comes first and is not scanned again. `None` when `cancel` was
/// raised or `root` cannot be read.
pub fn scan(root: &Path, known: Option<Node>, cancel: &AtomicBool, progress: &Progress, mut found: impl FnMut(Node)) -> Option<()> {
    let device = fs::metadata(root).ok()?.dev();
    let entries = fs::read_dir(root).ok()?;
    let known_name = known.as_ref().map(|node| node.name.clone());
    if let Some(node) = known {
        found(node);
    }
    for entry in entries.flatten() {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        if known_name.as_deref() == Some(entry.file_name().to_string_lossy().as_ref()) {
            continue;
        }
        if let Some(node) = scan_item(&entry.path(), device, cancel, progress) {
            found(node);
        }
    }
    (!cancel.load(Ordering::Relaxed)).then_some(())
}

/// The node at `names` under `node` (`[]`: `node` itself); `None` when one
/// of them is not there (not scanned yet, or among the small ones).
#[must_use]
pub fn find<'a>(node: &'a Node, names: &[String]) -> Option<&'a Node> {
    names.iter().try_fold(node, |node, name| node.children.iter().find(|child| child.is_named(name)))
}

impl Node {
    fn is_named(&self, name: &str) -> bool {
        !matches!(self.kind, Kind::Rest(_)) && self.name == name
    }
}

fn scan_item(path: &Path, device: u64, cancel: &AtomicBool, progress: &Progress) -> Option<Node> {
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    let metadata = fs::symlink_metadata(path).ok()?;
    let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    // Another file system is not this directory's space (a mount inside).
    if metadata.is_dir() && metadata.dev() == device {
        let mut children: Vec<Node> = fs::read_dir(path)
            .map(|entries| entries.flatten().filter_map(|entry| scan_item(&entry.path(), device, cancel, progress)).collect())
            .unwrap_or_default();
        let size = children.iter().map(|child| child.size).sum();
        prune(&mut children, size);
        return Some(Node { name, size, kind: Kind::Directory, children });
    }
    if metadata.is_dir() {
        return None;
    }
    // Links and other special files take no space worth showing.
    let size = if metadata.is_file() { metadata.len() } else { 0 };
    progress.files.fetch_add(1, Ordering::Relaxed);
    progress.bytes.fetch_add(size, Ordering::Relaxed);
    Some(Node { name, size, kind: Kind::File, children: Vec::new() })
}

/// Largest first; the small ones taken together (see [`MAX_CHILDREN`]).
pub fn prune(children: &mut Vec<Node>, total: u64) {
    children.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.name.cmp(&b.name)));
    let smallest = total / MIN_SHARE;
    let keep = children.iter().take(MAX_CHILDREN).take_while(|child| child.size > smallest && child.size > 0).count();
    if keep < children.len() {
        let rest: Vec<Node> = children.drain(keep..).collect();
        let count = rest.iter().map(count_items).sum();
        let size = rest.iter().map(|node| node.size).sum();
        if size > 0 {
            children.push(Node { name: String::new(), size, kind: Kind::Rest(count), children: Vec::new() });
        }
    }
}

fn count_items(node: &Node) -> u64 {
    match node.kind {
        Kind::File => 1,
        Kind::Rest(count) => count,
        Kind::Directory => 1 + node.children.iter().map(count_items).sum::<u64>(),
    }
}

/// A rectangle of the map.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Rectangles for `sizes` (largest first) filling `area` in proportion,
/// as square as they can be: rows along the shorter side, each row taking
/// items while that makes its worst rectangle squarer. Sizes of 0 get
/// empty rectangles.
#[must_use]
pub fn squarify(sizes: &[u64], area: Rect) -> Vec<Rect> {
    let mut rects = vec![Rect { x: area.x, y: area.y, width: 0.0, height: 0.0 }; sizes.len()];
    #[expect(clippy::cast_precision_loss, reason = "proportions on screen")]
    let total: f64 = sizes.iter().map(|&size| size as f64).sum();
    if total <= 0.0 || area.width <= 0.0 || area.height <= 0.0 {
        return rects;
    }
    let scale = area.width * area.height / total;
    #[expect(clippy::cast_precision_loss, reason = "proportions on screen")]
    let areas: Vec<f64> = sizes.iter().map(|&size| size as f64 * scale).collect();
    let mut free = area;
    let mut start = 0;
    while start < areas.len() {
        let side = free.width.min(free.height);
        let mut end = start + 1;
        while end < areas.len() && worst(&areas[start..=end], side) <= worst(&areas[start..end], side) {
            end += 1;
        }
        let row: f64 = areas[start..end].iter().sum();
        let thickness = if side > 0.0 { row / side } else { 0.0 };
        let mut offset = 0.0;
        for (index, &item) in areas[start..end].iter().enumerate() {
            let length = if thickness > 0.0 { item / thickness } else { 0.0 };
            rects[start + index] = if free.width >= free.height {
                // A column on the left.
                Rect { x: free.x, y: free.y + offset, width: thickness, height: length }
            } else {
                // A row at the top.
                Rect { x: free.x + offset, y: free.y, width: length, height: thickness }
            };
            offset += length;
        }
        if free.width >= free.height {
            free.x += thickness;
            free.width = (free.width - thickness).max(0.0);
        } else {
            free.y += thickness;
            free.height = (free.height - thickness).max(0.0);
        }
        start = end;
    }
    rects
}

/// The worst aspect ratio of a row of `areas` along a side of `side`.
fn worst(areas: &[f64], side: f64) -> f64 {
    let sum: f64 = areas.iter().sum();
    let (min, max) = areas.iter().fold((f64::MAX, 0.0_f64), |(min, max), &area| (min.min(area), max.max(area)));
    if sum <= 0.0 || min <= 0.0 {
        return f64::MAX;
    }
    let side2 = side * side;
    let sum2 = sum * sum;
    (side2 * max / sum2).max(sum2 / (side2 * min))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::*;

    fn file(name: &str, size: u64) -> Node {
        Node { name: name.to_owned(), size, kind: Kind::File, children: Vec::new() }
    }

    #[test]
    fn the_rectangles_fill_the_area_in_proportion() {
        let area = Rect { x: 10.0, y: 20.0, width: 600.0, height: 400.0 };
        let sizes = [600, 600, 400, 300, 200, 100, 100, 50, 30, 20];
        let rects = squarify(&sizes, area);
        let total: u64 = sizes.iter().sum();
        for (rect, &size) in rects.iter().zip(&sizes) {
            #[expect(clippy::cast_precision_loss, reason = "a test")]
            let expected = area.width * area.height * size as f64 / total as f64;
            assert!((rect.width * rect.height - expected).abs() < 0.01, "{rect:?} for {size}");
            assert!(rect.x >= area.x - 1e-9 && rect.y >= area.y - 1e-9, "{rect:?}");
            assert!(rect.x + rect.width <= area.x + area.width + 1e-9, "{rect:?}");
            assert!(rect.y + rect.height <= area.y + area.height + 1e-9, "{rect:?}");
        }
        // Square enough: the big ones are not slivers.
        for rect in &rects[..4] {
            let aspect = rect.width.max(rect.height) / rect.width.min(rect.height);
            assert!(aspect < 3.0, "{rect:?}");
        }
        // Nothing to lay out.
        assert!(squarify(&[0, 0], area).iter().all(|rect| rect.width == 0.0));
    }

    #[test]
    fn small_items_are_taken_together() {
        let mut children: Vec<Node> = (1..=300).map(|index| file(&format!("f{index}"), index)).collect();
        children.push(file("big", 1_000_000));
        let total = children.iter().map(|child| child.size).sum();
        prune(&mut children, total);
        assert_eq!(children[0].name, "big");
        let rest = children.last().unwrap();
        assert!(matches!(rest.kind, Kind::Rest(count) if count > 0), "{rest:?}");
        assert_eq!(children.iter().map(|child| child.size).sum::<u64>(), total);
        assert!(children.len() <= MAX_CHILDREN + 1);
    }

    #[test]
    fn a_directory_is_scanned_with_what_is_in_it() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("a/b")).unwrap();
        fs::write(dir.path().join("a/b/big"), vec![0; 5000]).unwrap();
        fs::write(dir.path().join("a/small"), vec![0; 100]).unwrap();
        fs::write(dir.path().join("top"), vec![0; 300]).unwrap();
        std::os::unix::fs::symlink(dir.path().join("top"), dir.path().join("link")).unwrap();
        let (cancel, progress) = (AtomicBool::new(false), Progress::default());
        let mut found = Vec::new();
        scan(dir.path(), None, &cancel, &progress, |node| found.push(node)).unwrap();
        found.sort_by(|a, b| a.name.cmp(&b.name));
        let names: Vec<&str> = found.iter().map(|node| node.name.as_str()).collect();
        assert_eq!(names, ["a", "link", "top"]);
        assert_eq!(found[0].size, 5100);
        assert!(found[0].is_directory());
        assert_eq!(found[0].children[0].name, "b");
        assert_eq!(found[1].size, 0, "a link takes no space");
        assert_eq!(progress.bytes.load(Ordering::Relaxed), 5400);
        // Found by names, the way down.
        let tree = Node { name: String::new(), size: 0, kind: Kind::Directory, children: found.clone() };
        assert_eq!(find(&tree, &["a".to_owned(), "b".to_owned(), "big".to_owned()]).map(|node| node.size), Some(5000));
        assert_eq!(find(&tree, &["a".to_owned(), "none".to_owned()]), None);
        assert_eq!(find(&tree, &[]).map(|node| node.children.len()), Some(3));

        // A part known already is not scanned again: it comes as it was.
        let mut known = found[0].clone();
        known.size = 1;
        let mut again = Vec::new();
        scan(dir.path(), Some(known), &cancel, &progress, |node| again.push(node)).unwrap();
        assert_eq!(again.iter().filter(|node| node.name == "a").map(|node| node.size).collect::<Vec<_>>(), [1]);
        assert_eq!(again.len(), 3);

        cancel.store(true, Ordering::Relaxed);
        assert_eq!(scan(dir.path(), None, &cancel, &progress, |_| {}), None);
    }
}
