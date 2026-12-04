use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Condvar, Mutex, MutexGuard},
    time::Duration,
};

use crate::indexer;
use crate::library;

pub struct Photo {
    pub path: PathBuf,
    /// Name of the group folder the photo is in, if any.
    pub group: Option<String>,
    /// (year, month, day) the photo was taken, if the camera recorded it.
    pub date: Option<(u16, u8, u8)>,
    /// EXIF orientation, 1-8 (1 = already upright).
    pub orientation: u32,
    pub favorite: bool,
}

pub const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

#[derive(Clone, Copy)]
pub enum Mode {
    All,
    Spring,
    Summer,
    Autumn,
    Winter,
    Favorites,
}

impl Mode {
    pub fn next(self) -> Mode {
        match self {
            Mode::All => Mode::Spring,
            Mode::Spring => Mode::Summer,
            Mode::Summer => Mode::Autumn,
            Mode::Autumn => Mode::Winter,
            Mode::Winter => Mode::Favorites,
            Mode::Favorites => Mode::All,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Mode::All => "All Photos",
            Mode::Spring => "Spring",
            Mode::Summer => "Summer",
            Mode::Autumn => "Autumn",
            Mode::Winter => "Winter",
            Mode::Favorites => "Favorites",
        }
    }

    /// Get the month a photo was taken
    /// If it doesn't have a month attached, return All
    pub fn get_month(photo: &Photo) -> Self {
        let month = photo.date.map(|(_, month, _)| month).unwrap_or(13);
        match month {
            3 | 4 | 5 => Mode::Spring,
            6 | 7 | 8 => Mode::Summer,
            9 | 10 | 11 => Mode::Autumn,
            12 | 1 | 2 => Mode::Winter,
            _ => Mode::All,
        }
    }
}

/// A small random number generator (xorshift64), seeded from the system.
/// Plenty for shuffling photos; not for anything secret.
pub struct Rng(u64);

impl Rng {
    pub fn new() -> Rng {
        let mut seed = [1u8; 8];
        if let Ok(mut f) = fs::File::open("/dev/urandom") {
            let _ = std::io::Read::read_exact(&mut f, &mut seed);
        }
        Rng(u64::from_le_bytes(seed) | 1)
    }

    /// A number from 0 to n - 1 (n must be above 0).
    pub fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

/// The order photos play in, cycled by the strategy button.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Strategy {
    /// The shuffled order the photos were read in (new every boot).
    Random,
    /// By date taken, oldest first. Undated photos come last.
    Chronological,
    /// In date order, but moving on a random 1 to JUMP_MAX photos each
    /// time, so it skips around photos taken near each other.
    Jump,
}

impl Strategy {
    pub fn next(self) -> Strategy {
        match self {
            Strategy::Random => Strategy::Chronological,
            Strategy::Chronological => Strategy::Jump,
            Strategy::Jump => Strategy::Random,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Strategy::Random => "Random",
            Strategy::Chronological => "By Date",
            Strategy::Jump => "Jump",
        }
    }
}

// A map of the file system into the appropriate categories
struct FSMapInner {
    /// USB root that holds the IMAGES folder and FAVORITES_FILE.
    root: PathBuf,
    /// The archiver's cache, laid out like IMAGES on the stick.
    cache: PathBuf,
    /// Where each photo is read from: its cached copy when that is up to
    /// date, otherwise the original on the stick.
    photos: Vec<PathBuf>,
    /// Group of each photo, matching `photos`.
    groups: Vec<Option<String>>,
    /// Date taken of each photo, matching `photos`.
    dates: Vec<Option<(u16, u8, u8)>>,
    /// Everything in FAVORITES_FILE, as paths relative to IMAGES. Kept even
    /// for photos not (yet) found, so saving never drops a favorite.
    favorite_names: BTreeSet<String>,
    // These map back into self.photos and are kept sorted, so "next" in any
    // mode follows the same (shuffled) order as All Photos.
    spring: Vec<usize>,
    summer: Vec<usize>,
    autumn: Vec<usize>,
    winter: Vec<usize>,
    favorites: Vec<usize>,
    /// Set once the indexer has gone through the whole stick.
    indexed: bool,
}

impl FSMapInner {
    fn push_photo(&mut self, photo: &Photo) -> usize {
        self.photos.push(photo.path.clone());
        self.groups.push(photo.group.clone());
        self.dates.push(photo.date);
        let new_index = self.photos.len() - 1;

        // Update Season Buffers
        match Mode::get_month(photo) {
            Mode::Spring => self.spring.push(new_index),
            Mode::Summer => self.summer.push(new_index),
            Mode::Autumn => self.autumn.push(new_index),
            Mode::Winter => self.winter.push(new_index),
            _ => { /* No date attached to image */ }
        }
        if photo.favorite {
            self.favorites.push(new_index);
        }

        new_index
    }

    /// The indices into `photos` that belong to `mode`, or None for All.
    fn list(&self, mode: Mode) -> Option<&[usize]> {
        match mode {
            Mode::All => None,
            Mode::Spring => Some(&self.spring),
            Mode::Summer => Some(&self.summer),
            Mode::Autumn => Some(&self.autumn),
            Mode::Winter => Some(&self.winter),
            Mode::Favorites => Some(&self.favorites),
        }
    }

    /// How `path` is written in FAVORITES_FILE: relative to IMAGES, with `/`.
    /// A cached copy has the same key as the photo on the stick.
    fn key(&self, path: &Path) -> String {
        let rel = path
            .strip_prefix(self.root.join(library::IMAGES))
            .or_else(|_| path.strip_prefix(&self.cache))
            .unwrap_or(path);
        let parts: Vec<_> = rel.iter().map(|p| p.to_string_lossy()).collect();
        parts.join("/")
    }

    /// Where photo `i` sorts by date: dated photos oldest first, then the
    /// undated ones, ties broken by the (shuffled) read order.
    fn date_key(&self, i: usize) -> (bool, Option<(u16, u8, u8)>, usize) {
        let date = self.dates.get(i).copied().flatten();
        (date.is_none(), date, i)
    }

    /// The photo in `mode` taken next after photo `cur`, wrapping around to
    /// the oldest. A look through the whole list, which is plenty fast for
    /// one step every slide, and stays right while photos are still added.
    fn next_by_date(&self, cur: usize, mode: Mode) -> Option<usize> {
        let all: Vec<usize>;
        let list = match self.list(mode) {
            Some(list) => list,
            None => {
                all = (0..self.photos.len()).collect();
                &all
            }
        };
        let here = self.date_key(cur);
        let later = list.iter().copied().filter(|&i| self.date_key(i) > here);
        later
            .min_by_key(|&i| self.date_key(i))
            .or_else(|| list.iter().copied().min_by_key(|&i| self.date_key(i)))
    }

    fn next_index(&self, cur: usize, mode: Mode) -> Option<usize> {
        match self.list(mode) {
            None if self.photos.is_empty() => None,
            None => Some((cur + 1) % self.photos.len()),
            Some([]) => None,
            Some(list) => {
                // First entry after `cur`, wrapping around to the start.
                let after = list.partition_point(|&i| i <= cur);
                Some(*list.get(after).unwrap_or(&list[0]))
            }
        }
    }
}

/// A map of the file system into the appropriate categories.
///
/// Shared (in an `Arc`) by the indexer, which fills it in while it scans the
/// stick, and the presenter, which shows photos from it. Photos are only ever
/// appended, so an index into the map stays valid for the life of the program.
pub struct FSMap {
    inner: Mutex<FSMapInner>,
    /// Signalled whenever a photo is added or indexing finishes.
    changed: Condvar,
}

impl FSMap {
    pub fn new(root: &Path, cache: &Path) -> Self {
        Self {
            inner: Mutex::new(FSMapInner {
                root: root.to_path_buf(),
                cache: cache.to_path_buf(),
                photos: Vec::new(),
                groups: Vec::new(),
                dates: Vec::new(),
                favorite_names: load_favorites(root),
                spring: Vec::new(),
                summer: Vec::new(),
                autumn: Vec::new(),
                winter: Vec::new(),
                favorites: Vec::new(),
                indexed: false,
            }),
            changed: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, FSMapInner> {
        // A panic while holding the lock can't leave the lists half-updated
        // in a harmful way, so just carry on with the data.
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Make room for `len` more photos, once the indexer knows how many.
    pub fn reserve(&self, len: usize) {
        let mut guard = self.lock();
        let fs = &mut *guard;
        fs.photos.reserve(len);
        fs.groups.reserve(len);
        fs.dates.reserve(len);
        for list in [
            &mut fs.spring,
            &mut fs.summer,
            &mut fs.autumn,
            &mut fs.winter,
        ] {
            list.reserve(len / 4);
        }
        fs.favorites.reserve(len / 10);
    }

    /// Add a photo and wake anyone waiting in `wait_for_photos`.
    pub fn add_photo(&self, photo: &Photo) -> usize {
        let index = self.lock().push_photo(photo);
        self.changed.notify_all();
        index
    }

    /// Called by the indexer when it has gone through the whole stick.
    pub fn finish_indexing(&self) {
        self.lock().indexed = true;
        self.changed.notify_all();
    }

    pub fn is_indexed(&self) -> bool {
        self.lock().indexed
    }

    /// Block until the indexer has gone through the whole stick.
    pub fn wait_until_indexed(&self) {
        let fs = self.lock();
        let _fs = self
            .changed
            .wait_while(fs, |fs| !fs.indexed)
            .unwrap_or_else(|e| e.into_inner());
    }

    /// Where every photo is read from, in index order.
    pub fn paths(&self) -> Vec<PathBuf> {
        self.lock().photos.clone()
    }

    /// Read photo `img` from `path` from now on (the archiver has just
    /// cached it). Its index, group, date and favorite stay the same.
    pub fn set_path(&self, img: usize, path: PathBuf) {
        if let Some(p) = self.lock().photos.get_mut(img) {
            *p = path;
        }
    }

    /// Block until there is at least one photo or indexing has finished.
    pub fn wait_for_photos(&self) {
        let fs = self.lock();
        let _fs = self
            .changed
            .wait_while(fs, |fs| fs.photos.is_empty() && !fs.indexed)
            .unwrap_or_else(|e| e.into_inner());
    }

    pub fn len(&self) -> usize {
        self.lock().photos.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Path of photo `img`, if there is one.
    pub fn get_photo(&self, img: usize) -> Option<PathBuf> {
        self.lock().photos.get(img).cloned()
    }

    /// Group of photo `img`, if it has one.
    pub fn get_group(&self, img: usize) -> Option<String> {
        self.lock().groups.get(img).cloned().flatten()
    }

    /// Whether FAVORITES_FILE lists the photo at `path`.
    pub fn is_listed_favorite(&self, path: &Path) -> bool {
        let fs = self.lock();
        fs.favorite_names.contains(&fs.key(path))
    }

    /// Add these photos to FAVORITES_FILE (used before they are indexed).
    pub fn add_listed_favorites(&self, paths: &[PathBuf]) {
        let (root, names) = {
            let mut fs = self.lock();
            for path in paths {
                let key = fs.key(path);
                fs.favorite_names.insert(key);
            }
            (fs.root.clone(), fs.favorite_names.clone())
        };
        if let Err(e) = save_favorites(&root, &names) {
            println!("[FSMap] Can't save favorites: {e}");
        }
    }

    pub fn is_favorite(&self, img: usize) -> bool {
        self.lock().favorites.binary_search(&img).is_ok()
    }

    /// Number of photos that `mode` would show (so far).
    pub fn count(&self, mode: Mode) -> usize {
        let fs = self.lock();
        fs.list(mode).map_or(fs.photos.len(), <[usize]>::len)
    }

    /// Index of the photo after `cur` in `mode`, wrapping around, or None if
    /// the mode has no photos. `cur` doesn't have to be in the mode itself
    /// (e.g. right after the mode changes).
    /// With `by_date`, the next by date taken instead of in shuffled order.
    pub fn get_next_index(&self, cur: usize, mode: Mode, by_date: bool) -> Option<usize> {
        let fs = self.lock();
        match by_date {
            true => fs.next_by_date(cur, mode),
            false => fs.next_index(cur, mode),
        }
    }

    /// Path of the photo after `cur` in `mode`, wrapping around. Returns an
    /// empty PathBuf if the mode has no photos; use `get_next_index` to tell
    /// that apart and to learn the new index.
    #[allow(dead_code)]
    pub fn get_next(&self, cur: usize, mode: Mode) -> PathBuf {
        let fs = self.lock();
        fs.next_index(cur, mode)
            .map(|i| fs.photos[i].clone())
            .unwrap_or_default()
    }

    /// Add photo `img` to FAVORITES_FILE, or take it off, and save the file
    /// to the stick. Returns whether the photo is a favorite afterwards, so
    /// if saving fails (bad index, stick pulled) it returns the unchanged
    /// state.
    pub fn toggle_favorite(&self, img: usize) -> bool {
        let (root, mut names, key, was_favorite) = {
            let fs = self.lock();
            let Some(path) = fs.photos.get(img) else {
                return false;
            };
            let was_favorite = fs.favorites.binary_search(&img).is_ok();
            (fs.root.clone(), fs.favorite_names.clone(), fs.key(path), was_favorite)
        };
        if was_favorite {
            names.remove(&key);
        } else {
            names.insert(key);
        }
        // Don't hold the lock while touching the stick, so the indexer can
        // keep adding photos meanwhile.
        if let Err(e) = save_favorites(&root, &names) {
            println!("[FSMap] Can't save favorites: {e}");
            return was_favorite;
        }

        let mut fs = self.lock();
        fs.favorite_names = names;
        match fs.favorites.binary_search(&img) {
            Ok(at) => {
                fs.favorites.remove(at);
            }
            Err(at) => fs.favorites.insert(at, img),
        }
        !was_favorite
    }
}

/// Read FAVORITES_FILE: one photo per line, `#` lines are comments.
fn load_favorites(root: &Path) -> BTreeSet<String> {
    let text = fs::read_to_string(root.join(indexer::FAVORITES_FILE)).unwrap_or_default();
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(String::from)
        .collect()
}

/// Write FAVORITES_FILE so that pulling the plug at any moment leaves either
/// the old list or the new one: write a copy, flush it, then swap it in.
fn save_favorites(root: &Path, names: &BTreeSet<String>) -> std::io::Result<()> {
    let mut text = String::from(
        "# Favorite photos, one per line, written by the photo frame.\n\
         # Paths are inside the photos folder, e.g. Beach Trip/IMG_0001.jpg\n",
    );
    for name in names {
        text += name;
        text.push('\n');
    }
    let path = root.join(indexer::FAVORITES_FILE);
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, text)?;
    fs::File::open(&tmp)?.sync_all()?;
    fs::rename(&tmp, &path)?;
    // Flush the rename to the stick too.
    let _ = Command::new("sync").status();
    Ok(())
}

#[derive(Clone, Copy)]
pub enum Button {
    Favorite,
    Mode,
    Strategy,
}

/// The latest button press, shared by the button threads and the presenter.
#[derive(Default)]
pub struct Buttons {
    pressed: Mutex<Option<Button>>,
    changed: Condvar,
}

impl Buttons {
    fn lock(&self) -> MutexGuard<'_, Option<Button>> {
        self.pressed.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Record a press and wake the presenter. A press that hasn't been
    /// handled yet is replaced, since only the latest one matters.
    pub fn press(&self, button: Button) {
        *self.lock() = Some(button);
        self.changed.notify_all();
    }

    /// Sleep until a button is pressed or `timeout` passes. Returns the
    /// press, or None on timeout.
    pub fn wait(&self, timeout: Duration) -> Option<Button> {
        let pressed = self.lock();
        let (mut pressed, _) = self
            .changed
            .wait_timeout_while(pressed, timeout, |p| p.is_none())
            .unwrap_or_else(|e| e.into_inner());
        pressed.take()
    }

    /// Forget any press that hasn't been handled.
    pub fn clear(&self) {
        *self.lock() = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::Arc, thread};

    fn photo(name: &str, month: Option<u8>, favorite: bool) -> Photo {
        Photo {
            path: PathBuf::from(name),
            group: None,
            date: month.map(|m| (2024, m, 1)),
            orientation: 1,
            favorite,
        }
    }

    fn map_of(root: &Path, photos: &[Photo]) -> FSMap {
        let map = FSMap::new(root, Path::new("/nowhere-cache"));
        for p in photos {
            map.add_photo(p);
        }
        map.finish_indexing();
        map
    }

    fn sample(root: &Path) -> FSMap {
        map_of(
            root,
            &[
                photo("a.jpg", Some(4), false),  // 0 spring
                photo("b.jpg", Some(7), true),   // 1 summer, fav
                photo("c.jpg", Some(5), false),  // 2 spring
                photo("d.jpg", None, true),      // 3 undated, fav
                photo("e.jpg", Some(12), false), // 4 winter
            ],
        )
    }

    #[test]
    fn next_wraps_within_each_mode() {
        let map = sample(Path::new("/nowhere"));
        assert_eq!(map.get_next(0, Mode::All), PathBuf::from("b.jpg"));
        assert_eq!(map.get_next(4, Mode::All), PathBuf::from("a.jpg"));
        assert_eq!(map.get_next(0, Mode::Spring), PathBuf::from("c.jpg"));
        assert_eq!(map.get_next(2, Mode::Spring), PathBuf::from("a.jpg"));
        // `cur` outside the mode jumps to the next photo that is in it.
        assert_eq!(map.get_next(1, Mode::Spring), PathBuf::from("c.jpg"));
        assert_eq!(map.get_next(1, Mode::Favorites), PathBuf::from("d.jpg"));
        assert_eq!(map.get_next(3, Mode::Favorites), PathBuf::from("b.jpg"));
        assert_eq!(map.get_next(0, Mode::Winter), PathBuf::from("e.jpg"));
        assert_eq!(map.get_next(0, Mode::Autumn), PathBuf::new());
        assert_eq!(map.get_next_index(0, Mode::Autumn, false), None);
        assert_eq!(map.count(Mode::Spring), 2);
    }

    #[test]
    fn by_date_follows_date_taken() {
        let map = map_of(
            Path::new("/nowhere"),
            &[
                photo("a.jpg", Some(4), false), // 0
                photo("b.jpg", Some(7), true),  // 1
                photo("c.jpg", Some(5), false), // 2
                photo("d.jpg", None, true),     // 3 undated: last
                photo("e.jpg", Some(2), false), // 4 oldest
                photo("f.jpg", Some(4), false), // 5 same date as a
            ],
        );
        let walk = |start: usize, mode: Mode| {
            let mut out = vec![];
            let mut i = start;
            for _ in 0..6 {
                i = map.get_next_index(i, mode, true).unwrap();
                out.push(i);
            }
            out
        };
        assert_eq!(walk(4, Mode::All), [0, 5, 2, 1, 3, 4]);
        assert_eq!(walk(0, Mode::Spring), [5, 2, 0, 5, 2, 0]);
        // `cur` outside the mode: the next in the mode taken after it.
        assert_eq!(map.get_next_index(4, Mode::Favorites, true), Some(1));
        assert_eq!(map.get_next_index(0, Mode::Autumn, true), None);
    }

    #[test]
    fn toggle_saves_favorites_file() {
        let root = std::env::temp_dir().join(format!("fsmap-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join(library::IMAGES).join("Trip")).unwrap();
        // A favorite whose photo isn't on the stick must survive a save.
        fs::write(root.join(indexer::FAVORITES_FILE), "# comment\nGone.jpg\n").unwrap();
        let file = root.join(library::IMAGES).join("Trip").join("x.jpg");
        fs::write(&file, b"not really a jpeg").unwrap();

        let mut p = photo("x.jpg", Some(6), false);
        p.path = file.clone();
        p.group = Some("Trip".into());
        let map = map_of(&root, &[p]);
        assert!(!map.is_listed_favorite(&file));
        assert_eq!(map.get_group(0).as_deref(), Some("Trip"));

        let listed = || load_favorites(&root).into_iter().collect::<Vec<_>>();
        assert!(map.toggle_favorite(0));
        assert!(file.exists(), "photo must not move");
        assert_eq!(listed(), ["Gone.jpg", "Trip/x.jpg"]);
        assert_eq!(map.get_next(0, Mode::Favorites), file);
        assert!(FSMap::new(&root, Path::new("/nowhere-cache")).is_listed_favorite(&file));

        assert!(!map.toggle_favorite(0));
        assert_eq!(listed(), ["Gone.jpg"]);
        assert_eq!(map.get_next_index(0, Mode::Favorites, false), None);

        // Bad index: nothing happens.
        assert!(!map.toggle_favorite(7));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cached_copy_shares_favorite_and_can_replace_path() {
        let (root, cache) = (Path::new("/stick"), Path::new("/photos-cache"));
        let map = FSMap::new(root, cache);
        map.inner.lock().unwrap().favorite_names.insert("Trip/x.jpg".into());
        let on_stick = root.join("photos/Trip/x.jpg");
        let cached = cache.join("Trip/x.jpg");
        assert!(map.is_listed_favorite(&on_stick));
        assert!(map.is_listed_favorite(&cached));
        assert!(!map.is_listed_favorite(&cache.join("y.jpg")));

        let mut p = photo("x.jpg", Some(6), true);
        p.path = on_stick;
        map.add_photo(&p);
        map.set_path(0, cached.clone());
        assert_eq!(map.paths(), [cached]);
        assert!(map.is_favorite(0));
    }

    #[test]
    fn presenter_wakes_on_first_photo_while_indexing() {
        let map = Arc::new(FSMap::new(Path::new("/nowhere"), Path::new("/nowhere-cache")));
        let indexer = Arc::clone(&map);
        let t = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            indexer.add_photo(&photo("a.jpg", None, false));
            thread::sleep(Duration::from_millis(50));
            indexer.add_photo(&photo("b.jpg", None, false));
            indexer.finish_indexing();
        });
        map.wait_for_photos();
        assert!(!map.is_empty());
        t.join().unwrap();
        assert!(map.is_indexed());
        assert_eq!(map.len(), 2);
    }

    #[test]
    fn wait_returns_once_indexing_finds_nothing() {
        let map = map_of(Path::new("/nowhere"), &[]);
        map.wait_for_photos();
        assert!(map.is_empty());
    }

    #[test]
    fn buttons_wake_waiter_or_time_out() {
        let buttons = Arc::new(Buttons::default());
        assert!(buttons.wait(Duration::from_millis(20)).is_none());
        let presser = Arc::clone(&buttons);
        let t = thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));
            presser.press(Button::Mode);
        });
        assert!(matches!(
            buttons.wait(Duration::from_secs(5)),
            Some(Button::Mode)
        ));
        t.join().unwrap();
        buttons.press(Button::Favorite);
        buttons.clear();
        assert!(buttons.wait(Duration::from_millis(10)).is_none());
    }
}
