//! Digital photo frame.
//!
//! Four kinds of thread, all of which sleep unless there is work to do:
//!   - indexer:   scans the USB stick once at start-up, then exits
//!   - archiver:  once the indexer is done, copies the stick's photos to the
//!                cache on the SSD, shrunk to the screen, then exits
//!   - input:     one per input device, blocked until a button is pressed
//!   - presenter: the main thread, wakes once per slide or on a button press
//!
//! They share two things, each a Mutex + Condvar:
//!   - FSMap:   the indexer adds photos as it finds them; the presenter shows
//!              them, starting as soon as the first one is in; the archiver
//!              points photos at their cached copies as it makes them
//!   - Buttons: the input threads record a press; the presenter acts on it

mod archiver;
mod common;
mod config;
mod fb;
mod icon;
mod indexer;
mod library;
mod presenter;

use std::fs::File;
use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;

use common::{Button, Buttons, FSMap};

pub type Res<T> = Result<T, Box<dyn std::error::Error>>;

// Linux key codes. The buttons are set up in /boot/firmware/config.txt to act
// as these keys, so a USB keyboard works too (handy for testing).
const KEY_F: u16 = 33; // toggle favorite
const KEY_M: u16 = 50; // next display mode
const KEY_S: u16 = 31; // next selection strategy

fn main() -> Res<()> {
    println!("Initing slideshow...");
    // photos.conf: the first argument, or /etc/photos.conf.
    let config_path = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(config::DEFAULT_PATH));
    let config = config::Config::load(&config_path);
    let root = config.photos_root.clone();
    println!("Loading PathBuf at {}", root.display());
    println!("Loading Frame Buffer");
    let fb = fb::Fb::open(&config);
    let cache = config.cache_root.clone();
    let map = Arc::new(FSMap::new(&root, &cache));
    let buttons = Arc::new(Buttons::default());

    println!("Starting threads");
    watch_buttons(&buttons);

    let index_map = Arc::clone(&map);
    let (index_root, index_cache) = (root.clone(), cache.clone());
    thread::spawn(move || {
        indexer::scan(&index_root, &index_cache, &index_map);
        index_map.finish_indexing();
    });

    // Waits for the indexer, so it never slows down the start.
    let archive_map = Arc::clone(&map);
    let cache_size = config.cache_size;
    thread::spawn(move || archiver::run(root, cache, cache_size, archive_map));

    presenter::run(fb, map, buttons)
}

/// Start one blocked reader thread per /dev/input/event* device.
fn watch_buttons(buttons: &Arc<Buttons>) {
    for entry in std::fs::read_dir("/dev/input")
        .into_iter()
        .flatten()
        .flatten()
    {
        if !entry.file_name().to_string_lossy().starts_with("event") {
            continue;
        }
        let buttons = Arc::clone(buttons);
        thread::spawn(move || {
            let Ok(mut dev) = File::open(entry.path()) else {
                return;
            };
            // struct input_event: a timeval (two machine words), then
            // u16 type, u16 code, i32 value.
            let len = 2 * std::mem::size_of::<usize>() + 8;
            let mut buf = [0u8; 24];
            while dev.read_exact(&mut buf[..len]).is_ok() {
                let e = &buf[len - 8..len];
                let kind = u16::from_le_bytes([e[0], e[1]]);
                let code = u16::from_le_bytes([e[2], e[3]]);
                let value = i32::from_le_bytes([e[4], e[5], e[6], e[7]]);
                if kind != 1 || value != 1 {
                    continue; // only key-down events
                }
                match code {
                    KEY_F => buttons.press(Button::Favorite),
                    KEY_M => buttons.press(Button::Mode),
                    KEY_S => buttons.press(Button::Strategy),
                    _ => {}
                }
            }
        });
    }
}
