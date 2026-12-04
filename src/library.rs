//! Where the photos are, shared by the indexer and the archiver.
//!
//! The stick holds them in `photos/`, either loose or in a group folder
//! directly inside it. The cache on the SSD (`cache_root`) is laid out the
//! same way, so `Trip/IMG_1.jpg` on the stick is `Trip/IMG_1.jpg` in the
//! cache, with the same name, just shrunk to the screen.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Folder on the stick holding the photos. Each folder inside it is a group.
pub const IMAGES: &str = "photos";

/// Photos whose shape is close to the screen's are zoomed to fill it,
/// losing at most this share of the picture off two opposite edges. Others
/// are shown whole, over a blurred copy of themselves instead of black bars.
/// The archiver uses it too, to shrink each photo to the size it is shown at.
pub const MAX_CROP: f32 = 0.15;

pub struct Entry {
    /// Where the photo is, relative to the folder listed, with `/`
    /// (e.g. `Trip/IMG_1.jpg`). The same on the stick and in the cache.
    pub rel: String,
    /// Name of the group folder it is in, if any.
    pub group: Option<String>,
    pub path: PathBuf,
}

pub struct Listing {
    pub entries: Vec<Entry>,
    /// Whether the folder itself could be read (e.g. the stick is in).
    pub found: bool,
    /// False if the folder, or one of its groups, couldn't be read, so some
    /// photos may be missing. Nothing is ever deleted from the cache on the
    /// strength of an incomplete listing.
    pub complete: bool,
}

/// Every JPEG directly in `dir` or in a group folder directly inside it.
/// Folders inside a group are skipped, as are hidden files (macOS writes
/// "._photo.jpg" junk and ".Trashes" folders; the archiver's half-written
/// files are hidden too).
pub fn list(dir: &Path, tag: &str) -> Listing {
    let mut listing = Listing { entries: Vec::new(), found: true, complete: true };
    let Some(top) = visible(dir, tag, &mut listing.complete) else {
        listing.found = false;
        listing.complete = false;
        return listing;
    };
    for entry in top {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if !path.is_dir() {
            if is_jpeg(&path, tag) {
                listing.entries.push(Entry { rel: name, group: None, path });
            }
            continue;
        }
        // A group: photos directly inside it count, deeper folders don't.
        let Some(inner) = visible(&path, tag, &mut listing.complete) else {
            println!("[{tag}] Can't read group {:?}", path);
            listing.complete = false;
            continue;
        };
        for inner in inner {
            let file = inner.path();
            if file.is_dir() {
                println!("[{tag}] Skipping {:?}: groups can't hold folders", file);
            } else if is_jpeg(&file, tag) {
                let rel = format!("{name}/{}", inner.file_name().to_string_lossy());
                listing.entries.push(Entry { rel, group: Some(name.clone()), path: file });
            }
        }
    }
    listing
}

/// Entries of `dir`, skipping hidden ones. None if `dir` can't be read; an
/// entry that can't be read clears `complete`.
fn visible(dir: &Path, tag: &str, complete: &mut bool) -> Option<Vec<fs::DirEntry>> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).ok()? {
        match entry {
            Ok(e) if e.file_name().to_string_lossy().starts_with('.') => {}
            Ok(e) => out.push(e),
            Err(e) => {
                println!("[{tag}] Error reading {:?}: {e}", dir);
                *complete = false;
            }
        }
    }
    Some(out)
}

pub fn is_jpeg(path: &Path, tag: &str) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    let ok = name.ends_with(".jpg") || name.ends_with(".jpeg");
    if !ok {
        println!("[{tag}] Skipping file {:?}", path);
    }
    ok
}

/// When the file was last changed. A cached copy is given the same time as
/// the photo it was made from, so a photo replaced on the stick (same name,
/// new picture) is noticed and cached again.
pub fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Whether the cached copy at `cached` was made from the photo at `original`
/// as it is now.
pub fn is_fresh(cached: &Path, original: &Path) -> bool {
    match (modified(cached), modified(original)) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}
