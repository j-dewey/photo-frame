//! Scans the USB stick once, adding each photo to the shared FSMap.
//! Only the headers of each file are read, so this is quick.
//!
//! Photos the archiver has already copied to the cache on the SSD are read
//! from there instead, which is much quicker than the stick.

use exif::{In, Tag, Value};
use jpeg_decoder::{Decoder, PixelFormat};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::BufReader;
use std::path::Path;

use crate::common::{FSMap, Photo, Rng};
use crate::library::{self, IMAGES};

/// List of favorite photos on the stick, one per line, relative to IMAGES.
pub const FAVORITES_FILE: &str = "favorites.txt";
/// Where older versions kept favorites (by moving them here). Photos found
/// here are moved back into IMAGES and added to FAVORITES_FILE.
const OLD_FAVORITES: &str = "favorites";

/// Add every readable JPEG in IMAGES, and in each group folder inside it, to
/// `map`, in a fresh random order. Photos go in one at a time, so the
/// presenter can start showing them before the scan is finished.
///
/// Each photo is read from its copy in `cache` if that is up to date. If the
/// stick is missing (or partly unreadable), the cached copies of the photos
/// that couldn't be listed are shown instead.
pub fn scan(root: &Path, cache: &Path, map: &FSMap) {
    adopt_old_favorites(root, map);

    // Listing the folders is quick; reading each file is the slow part. So
    // list and shuffle first, then read and add the files in that order.
    let images = root.join(IMAGES);
    println!("[Scanner] Scanning dir {:?}", images);
    let usb = library::list(&images, "Scanner");
    if !usb.found {
        println!("[Scanner] Can't read {:?}; showing only the cache", images);
    }
    let mut cached: HashMap<String, library::Entry> = library::list(cache, "Scanner")
        .entries
        .into_iter()
        .map(|e| (e.rel.clone(), e))
        .collect();

    let mut files = Vec::new();
    let mut from_cache = 0;
    for entry in usb.entries {
        match cached.remove(&entry.rel) {
            Some(copy) if library::is_fresh(&copy.path, &entry.path) => {
                files.push((copy.path, copy.group));
                from_cache += 1;
            }
            _ => files.push((entry.path, entry.group)),
        }
    }
    if !usb.complete {
        from_cache += cached.len();
        files.extend(cached.into_values().map(|e| (e.path, e.group)));
    }
    println!("[Scanner] {} photos, {} of them from the cache", files.len(), from_cache);
    shuffle(&mut files);
    map.reserve(files.len());

    let mut count = 0;
    for (path, group) in files {
        if !is_readable(&path) {
            println!("[Scanner] Skipping unreadable photo {:?}", path);
            continue;
        }
        println!("[Scanner] Reading file {:?}", path);
        let (date, orientation) = read_exif(&path);
        let favorite = map.is_listed_favorite(&path);
        map.add_photo(&Photo {
            path,
            group,
            date,
            orientation,
            favorite,
        });
        count += 1;
    }

    println!("[Scanner] Found {} photos", count);
}

/// Entries of `dir`, skipping hidden ones (macOS writes "._photo.jpg" junk
/// and ".Trashes" folders).
fn visible(dir: &Path) -> impl Iterator<Item = fs::DirEntry> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
}

/// Move photos from the old favorites/ folder into IMAGES and list them as
/// favorites, so a stick set up by an older version keeps its favorites.
fn adopt_old_favorites(root: &Path, map: &FSMap) {
    let (old, images) = (root.join(OLD_FAVORITES), root.join(IMAGES));
    let mut moved = Vec::new();
    for entry in visible(&old) {
        let (from, to) = (entry.path(), images.join(entry.file_name()));
        if !library::is_jpeg(&from, "Scanner") {
            continue;
        }
        if to.exists() {
            println!("[Scanner] Can't move old favorite {:?}: {:?} exists", from, to);
            continue;
        }
        let _ = fs::create_dir_all(&images);
        match fs::rename(&from, &to) {
            Ok(()) => moved.push(to),
            Err(e) => println!("[Scanner] Can't move old favorite {:?}: {e}", from),
        }
    }
    if !moved.is_empty() {
        println!("[Scanner] Moved {} old favorites into {:?}", moved.len(), images);
        map.add_listed_favorites(&moved);
    }
    // Only goes if empty, so nothing is ever lost.
    let _ = fs::remove_dir(&old);
}

/// Whether the presenter can decode this JPEG: its header parses and it is
/// in a colour format we can show (not e.g. CMYK).
fn is_readable(path: &Path) -> bool {
    let Ok(file) = File::open(path) else {
        return false;
    };
    let mut decoder = Decoder::new(BufReader::new(file));
    decoder.read_info().is_ok()
        && matches!(
            decoder.info().map(|info| info.pixel_format),
            Some(PixelFormat::RGB24 | PixelFormat::L8)
        )
}

pub fn read_exif(path: &Path) -> (Option<(u16, u8, u8)>, u32) {
    let exif = File::open(path).ok().and_then(|f| {
        exif::Reader::new()
            .read_from_container(&mut BufReader::new(f))
            .ok()
    });
    let Some(exif) = exif else { return (None, 1) };

    let date = exif
        .get_field(Tag::DateTimeOriginal, In::PRIMARY)
        .and_then(|field| match &field.value {
            Value::Ascii(text) => exif::DateTime::from_ascii(text.first()?).ok(),
            _ => None,
        })
        .filter(|d| (1..=12).contains(&d.month))
        .map(|d| (d.year, d.month, d.day));
    let orientation = exif
        .get_field(Tag::Orientation, In::PRIMARY)
        .and_then(|field| field.value.get_uint(0))
        .unwrap_or(1);
    (date, orientation)
}

fn shuffle<T>(items: &mut [T]) {
    let mut rng = Rng::new();
    for i in (1..items.len()).rev() {
        items.swap(i, rng.below(i + 1));
    }
}
