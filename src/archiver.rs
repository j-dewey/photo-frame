//! Keeps a copy of every photo on the stick in the cache on the SSD, shrunk
//! to the screen, so the slideshow rarely has to wait on the USB stick.
//!
//! Runs once per boot, on its own thread, at the lowest priority:
//!   1. waits until the indexer is done, so it doesn't slow the start-up;
//!   2. waits for the stick, checking every POLL;
//!   3. deletes cached copies whose photo is no longer on the stick;
//!   4. makes a copy of each photo that has none, or whose photo changed,
//!      and points the slideshow at it straight away.
//!
//! The cache is laid out like `photos/` on the stick: `Trip/IMG_1.jpg` there
//! is `<cache_root>/Trip/IMG_1.jpg` here. Each copy is shrunk to the size the
//! slideshow shows it at on a `cache_size` screen (filling it, or fitting in
//! it), keeps the photo's EXIF (date taken, rotation), and is given the same
//! modified time as the photo, which is how a changed photo is noticed.
//! Copies are written under a hidden name and renamed into place, so the
//! slideshow never reads a half-written one.

use exif::{In, Tag};
use jpeg_decoder::{Decoder, PixelFormat};
use jpeg_encoder::{ColorType, Encoder};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::common::{FSMap, Photo};
use crate::indexer::read_exif;
use crate::library::{self, IMAGES, MAX_CROP};
use crate::Res;

const TAG: &str = "Archiver";
/// How often to look for the stick while it isn't there.
const POLL: Duration = Duration::from_secs(30);
/// JPEG quality of the cached copies, 1-100.
const QUALITY: u8 = 88;

pub fn run(root: PathBuf, cache: PathBuf, size: (usize, usize), map: Arc<FSMap>) {
    lower_priority();
    map.wait_until_indexed();

    let images = root.join(IMAGES);
    let mut said = false;
    let usb = loop {
        let listing = library::list(&images, TAG);
        if listing.found {
            break listing;
        }
        if !said {
            println!("[{TAG}] Waiting for the USB stick ({:?})", images);
            said = true;
        }
        thread::sleep(POLL);
    };
    if let Err(e) = fs::create_dir_all(&cache) {
        println!("[{TAG}] Can't make the cache {:?}: {e}", cache);
        return;
    }
    println!("[{TAG}] Updating the cache {:?} from {} photos", cache, usb.entries.len());

    let removed = if usb.complete {
        prune(&cache, &usb.entries)
    } else {
        println!("[{TAG}] Couldn't read all of the stick; not removing anything from the cache");
        0
    };

    // Where each photo the slideshow knows about is, so it can be pointed
    // at the new copy.
    let mut shown: HashMap<PathBuf, usize> =
        map.paths().into_iter().enumerate().map(|(i, p)| (p, i)).collect();
    let (mut made, mut failed, mut added) = (0, 0, 0);
    for entry in &usb.entries {
        let copy = cache.join(&entry.rel);
        if !library::is_fresh(&copy, &entry.path) {
            if let Err(e) = make_copy(&entry.path, &copy, size) {
                println!("[{TAG}] Can't cache {:?}: {e}", entry.path);
                failed += 1;
                continue;
            }
            made += 1;
        }
        if let Some(i) = shown.remove(&entry.path) {
            map.set_path(i, copy);
        } else if !shown.contains_key(&copy) {
            // Not in the slideshow yet: the stick wasn't in when it started.
            let (date, orientation) = read_exif(&copy);
            let favorite = map.is_listed_favorite(&copy);
            shown.insert(copy.clone(), map.add_photo(&Photo {
                path: copy,
                group: entry.group.clone(),
                date,
                orientation,
                favorite,
            }));
            added += 1;
        }
    }
    println!(
        "[{TAG}] Done: {made} copied, {removed} removed, {failed} couldn't be read, \
         {added} new to the slideshow"
    );
}

/// Delete cached copies of photos that aren't on the stick any more, and
/// leftovers from an interrupted run. Returns how many copies went.
fn prune(cache: &Path, on_stick: &[library::Entry]) -> usize {
    let keep: HashSet<&str> = on_stick.iter().map(|e| e.rel.as_str()).collect();
    let mut removed = 0;
    for entry in library::list(cache, TAG).entries {
        if keep.contains(entry.rel.as_str()) {
            continue;
        }
        match fs::remove_file(&entry.path) {
            Ok(()) => removed += 1,
            Err(e) => println!("[{TAG}] Can't remove {:?}: {e}", entry.path),
        }
    }
    // Half-written copies, then group folders left empty (remove_dir only
    // removes empty ones).
    let dirs = fs::read_dir(cache).into_iter().flatten().flatten().map(|e| e.path());
    for dir in std::iter::once(cache.to_path_buf()).chain(dirs.filter(|p| p.is_dir())) {
        for file in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let name = file.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') && name.ends_with(".tmp") {
                let _ = fs::remove_file(file.path());
            }
        }
        if dir != cache {
            let _ = fs::remove_dir(&dir);
        }
    }
    removed
}

/// Write a copy of the photo at `src` to `dst`, shrunk for a `size` screen.
fn make_copy(src: &Path, dst: &Path, size: (usize, usize)) -> Res<()> {
    let name = dst.file_name().ok_or("no file name")?.to_string_lossy();
    let tmp = dst.with_file_name(format!(".{name}.tmp"));
    fs::create_dir_all(dst.parent().ok_or("no folder")?)?;
    let result = write_copy(src, &tmp, size).and_then(|()| {
        // Same time as the photo, so is_fresh knows it is up to date. Flush
        // before the rename, so a power cut can't leave a broken copy.
        let file = File::options().write(true).open(&tmp)?;
        file.set_modified(fs::metadata(src)?.modified()?)?;
        file.sync_all()?;
        fs::rename(&tmp, dst)?;
        Ok(())
    });
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn write_copy(src: &Path, tmp: &Path, (w, h): (usize, usize)) -> Res<()> {
    let mut decoder = Decoder::new(BufReader::new(File::open(src)?));
    decoder.read_info()?;
    let info = decoder.info().ok_or("no image info")?;
    let (color, channels) = match info.pixel_format {
        PixelFormat::RGB24 => (ColorType::Rgb, 3),
        PixelFormat::L8 => (ColorType::Luma, 1),
        _ => return Err("unsupported JPEG colour format".into()),
    };
    let orientation = decoder
        .exif_data()
        .and_then(|raw| exif::Reader::new().read_raw(raw.to_vec()).ok())
        .and_then(|exif| exif.get_field(Tag::Orientation, In::PRIMARY)?.value.get_uint(0))
        .unwrap_or(1);

    // The scale the slideshow will show it at (see render in presenter.rs).
    // The photo is stored as taken, so a sideways one is fitted to a
    // sideways screen.
    let (iw, ih) = (info.width as f32, info.height as f32);
    let (sw, sh) = match orientation {
        5..=8 => (h as f32, w as f32),
        _ => (w as f32, h as f32),
    };
    let fit = f32::min(sw / iw, sh / ih);
    let cover = f32::max(sw / iw, sh / ih);
    let scale = if fit / cover >= 1.0 - MAX_CROP { cover } else { fit };
    if scale >= 1.0 {
        // Already no bigger than the screen.
        fs::copy(src, tmp)?;
        return Ok(());
    }
    let ow = ((iw * scale).round() as usize).max(1);
    let oh = ((ih * scale).round() as usize).max(1);

    // Let the decoder do most of the shrinking (by 2, 4 or 8) as it decodes.
    let (dw, dh) = decoder.scale(ow as u16, oh as u16)?;
    let pixels = decoder.decode()?;
    let out = shrink(&pixels, dw as usize, dh as usize, channels, ow, oh);

    let mut encoder = Encoder::new_file(tmp, QUALITY)?;
    if let Some(raw) = decoder.exif_data() {
        let mut segment = b"Exif\0\0".to_vec();
        segment.extend_from_slice(raw);
        if segment.len() <= 65533 {
            encoder.add_app_segment(1, segment)?;
        }
    }
    encoder.encode(&out, ow as u16, oh as u16, color)?;
    Ok(())
}

/// Resize a sw*sh image to ow*oh by averaging each output pixel's patch of
/// input pixels (the input is at most about twice as big each way).
fn shrink(src: &[u8], sw: usize, sh: usize, ch: usize, ow: usize, oh: usize) -> Vec<u8> {
    let span = |i: usize, from: usize, to: usize| {
        let start = (i * from / to).min(from - 1);
        start..((i + 1) * from / to).clamp(start + 1, from)
    };
    let mut out = vec![0u8; ow * oh * ch];
    for y in 0..oh {
        let ys = span(y, sh, oh);
        for x in 0..ow {
            let xs = span(x, sw, ow);
            let n = (ys.len() * xs.len()) as u32;
            for c in 0..ch {
                let mut sum = 0u32;
                for sy in ys.clone() {
                    for sx in xs.clone() {
                        sum += src[(sy * sw + sx) * ch + c] as u32;
                    }
                }
                out[(y * ow + x) * ch + c] = ((sum + n / 2) / n) as u8;
            }
        }
    }
    out
}

/// Run this thread at the lowest CPU priority, so making copies never holds
/// up a slide. (On Linux each thread has its own nice value.)
#[cfg(target_os = "linux")]
fn lower_priority() {
    extern "C" {
        fn nice(inc: i32) -> i32;
    }
    // SAFETY: nice() only changes this thread's scheduling priority.
    unsafe { nice(19) };
}

#[cfg(not(target_os = "linux"))]
fn lower_priority() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shrink_averages_patches() {
        // 4x2 grey -> 2x1: each output is the mean of a 2x2 patch.
        let src = [0, 10, 100, 200, 20, 30, 100, 0];
        assert_eq!(shrink(&src, 4, 2, 1, 2, 1), [15, 100]);
        // Same size: unchanged.
        assert_eq!(shrink(&src, 4, 2, 1, 4, 2), src);
    }
}
