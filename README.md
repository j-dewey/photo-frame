# Slideshow

## Build on Mac ARM
`DOCKER_DEFAULT_PLATFORM=linux/amd64 cross build --release --target arm-unknown-linux-gnueabihf`

This causes it to build it for Linux rather than Mac

## Overview

A photo frame program for a Raspberry Pi. It shows the JPEGs on a USB stick
one at a time, with the date each was taken in the bottom-left corner.

- One small binary, four small dependencies, no desktop, no GPU, no network.
- It draws straight to the Linux framebuffer and then sleeps. Between slides it uses no CPU at all; it wakes once every 30 seconds or when a button is pressed.
- **Mode button** cycles All Photos -> Spring -> Summer -> Autumn -> Winter ->
  Favorites. When it changes, the mode's icon (from `icons/`) and name pop up
  in the middle of the screen for a moment. The icons are built into the program, so
  rebuild after changing them; `ICON_TIME` in `src/presenter.rs` sets how
  long they stay up.
- **Strategy button** cycles the order photos play in: Random -> By Date
  (oldest first; undated photos last) -> Jump (date order, but each slide
  moves on a random 1 to `JUMP_MAX` photos, skipping around nearby ones). Its icon pops up the same way. The
  photo on screen stays; the new order starts with the next slide. Every
  boot starts in Random.
- **Favorite button** adds the photo on screen to `favorites.txt` on the
  stick, or takes it off. Favorites have a `*` after the date.
- **Groups**: each folder inside `photos/` is a group, and its name shows
  above the date.

It has been tested against a simulated framebuffer and button device, not yet
on a real Pi, so expect to spend a little time on first boot.

## How it works

| File               | Job                                                            |
| ------------------ | -------------------------------------------------------------- |
| `src/main.rs`      | Starts everything; records button presses                      |
| `src/common.rs`    | `FSMap` (photos by season and favorite) and `Buttons`, shared between threads |
| `src/indexer.rs`   | Runs once at start: adds each photo to the `FSMap` as it reads it |
| `src/archiver.rs`  | Runs once the indexer is done: keeps shrunk copies of the photos on the SSD |
| `src/library.rs`   | Lists the photos on the stick or in the cache                  |
| `src/presenter.rs` | Runs forever: decodes, scales, captions and shows each photo   |
| `src/fb.rs`        | Writes pixels to `/dev/fb0`                                    |
| `src/icon.rs`      | The mode icons and the squircle behind them                    |

Things to know:

- **JPEG only.** `.jpg` / `.jpeg`. iPhone HEIC photos must be exported as JPEG
  first. Other files are ignored.
- In Random, photos play in an order that changes every boot.
- Photos close to the screen's shape are zoomed to fill it (losing at most
  15% off two edges). Others, such as tall phone photos, are shown whole over
  a blurred, darkened copy of themselves instead of black bars. Tune with
  `MAX_CROP`, `BG_DIM` and `BG_SHRINK` in `src/presenter.rs`.
- The slideshow starts as soon as the first photo has been read, while the
  rest of the stick is still being scanned.
- **The cache.** Reading from the stick is slow, so a background thread
  (the archiver) keeps a copy of every photo in `/photos-cache` on the SSD,
  shrunk to the 800x480 screen and laid out like `photos/` (same group
  folders, same file names). Each copy keeps the photo's date and rotation.
  It starts once the stick has been scanned, runs at the lowest priority,
  copies new or changed photos, and deletes copies of photos that are no
  longer on the stick. The slideshow switches to each copy as it is made,
  and from the next boot on reads everything it can from the cache. If the
  stick is missing at start-up, the cached photos are shown, and the
  archiver checks for the stick every 30 seconds.
- The stick is read once at start-up. Photos that can't be read are logged
  and skipped; the slideshow carries on with the rest.
- Seasons go by month (Mar-May, Jun-Aug, Sep-Nov, Dec-Feb). Photos with no
  "date taken" appear only in All Photos and Favorites, with no caption.
- Photos are read from `photos/` and from each group folder directly inside
  it. Folders inside a group are skipped (and logged).
- Group names show in a simple bitmap font: English and Western European
  letters (é, ñ, ü...) work; other characters show as `?`.
- The slide time is `SLIDE` at the top of `src/presenter.rs`.

## Testing without a screen

Settings live in `photos.conf`: `/etc/photos.conf` on the Pi, or any file
passed as the program's first argument. The example `photos.conf` in this
folder explains each one:

| Setting       | Default        | What it does                                              |
| ------------- | -------------- | --------------------------------------------------------- |
| `photos_root` | `/mnt/photos`  | Folder holding `photos/` and `favorites.txt`              |
| `fb_file`     | (none)         | Write each frame to this file while `/dev/fb0` is missing |
| `fb_size`     | `1920x1080`    | Size of the frames written to `fb_file`                   |
| `brightness`  | `100`          | Dims the picture, 1-100 percent (software only)           |
| `cache_root`  | `/photos-cache`| Where the shrunk copies of the photos are kept            |
| `cache_size`  | `800x480`      | The screen size the copies are shrunk for                 |

If `/dev/fb0` appears later (a screen is plugged in), the program switches to
it at the next slide and stops writing the file. A missing `photos.conf`
means all defaults; a bad line is logged and skipped.

This lets the program run anywhere, including a Mac. Frames are written as
raw 32-bit BGRA pixels, and `tools/fb2png.py` (standard Python only) turns
the latest one into a PNG:

```
cargo build
printf 'photos_root = %s\nfb_file = /tmp/fb.raw\nfb_size = 800x480\n' ~/test-stick > test.conf
./target/debug/slideshow test.conf
# in another terminal, whenever you want to look:
python3 tools/fb2png.py /tmp/fb.raw screen.png 800x480
```

The buttons read `/dev/input`, so they only work on Linux (a USB keyboard's
F, M and S keys). On a Mac you can check the slideshow, captions and messages,
but not the buttons.

### Watching the Pi's screen from your computer

`tools/pi-screen.py` shows the Pi's screen live in a browser tab, as if a
monitor were plugged in. It copies the picture over SSH every 2 seconds;
nothing needs installing on the Pi.

```
python3 tools/pi-screen.py <user>@<name>.local
```

It reads from wherever the slideshow is drawing: `/dev/fb0` when there is a
screen (or HDMI is forced on, step 3), otherwise the `fb_file` set in the
Pi's `/etc/photos.conf`, at its `fb_size`. It follows the slideshow when it
switches, and the bar at the top says which one you're looking at.

To pick one yourself:

| Option                 | Shows                                                    |
| ---------------------- | -------------------------------------------------------- |
| `--source screen`      | Only `/dev/fb0`                                          |
| `--source file`        | Only the `fb_file`, even if there is a screen            |
| `--file PATH`          | This file instead of the config's `fb_file`              |
| `--size WxH`           | That file's size, instead of the config's `fb_size`      |
| `--config PATH`        | A different `photos.conf` on the Pi                      |

Keep `fb_file` somewhere in RAM like `/dev/shm`: the whole file is rewritten
every slide, which would wear out the SD card.

`--interval` changes how often it refreshes. Each refresh copies a whole
screen (about 8 MB at 1920x1080), so keep it at a few seconds over Wi-Fi.
It only shows the screen; press the buttons (or F, M and S on a keyboard
plugged into the Pi) to drive it.

## The USB stick

Format it as **exFAT** (or FAT32) and name it **`FRAME`**. Lay it out as:

```
Instructions.txt
favorites.txt          <- the frame keeps the list of favorites here
photos/                <- put photos here...
  IMG_0001.jpg            (no group)
  Beach Trip/          <- ...or in a folder: the folder name is the group
    IMG_0002.jpg
```

To add photos: unplug the frame, put the stick in a computer, copy JPEGs into
`photos/` or a group folder inside it, put it back, plug the frame in. A
group can't have folders inside it.

To sort photos into groups without dragging files around, run:

```
tools/.venv/bin/python tools/photo-group.py /Volumes/FRAME
```

It opens a page in your browser that shows each ungrouped photo and its date,
with your groups on the right. Click a group (or press its number) to move
the photo there, **No group** (N) to leave it, **+ New group** to make one,
and U to undo. Photos you leave are remembered, so the next run carries on
where you stopped. `--all` goes through grouped photos too, and `--restart`
shows the ones you left again. Favorites stay favorites when they move.

`favorites.txt` lists one photo per line, as its path inside `photos/` (for
example `Beach Trip/IMG_0002.jpg`). You can edit it by hand. If you rename a
photo or move it to another group, it stops being a favorite. A stick from
an older version, with a `favorites/` folder, is converted at start-up: its
photos are moved into `photos/` and listed in `favorites.txt`.

## Parts

- Raspberry Pi. A **Zero 2 W** draws the least power and is fast enough;
  any Pi 3, 4 or 5 also works.
- HDMI screen (plus a mini-HDMI adapter for the Zero)
- microSD card, official power supply
- USB stick (plus a micro-USB OTG adapter for the Zero)
- Three push buttons

## Wiring the buttons

Each button connects a GPIO pin to ground. No resistors needed.

| Button   | GPIO   | Header pin | Other leg to     |
| -------- | ------ | ---------- | ---------------- |
| Favorite | GPIO17 | pin 11     | GND (pin 9)      |
| Mode     | GPIO27 | pin 13     | GND (pin 14)     |
| Strategy | GPIO22 | pin 15     | GND (pin 20)     |

## Setting up the Pi

### 1. Install the OS

Use Raspberry Pi Imager to write **Raspberry Pi OS Lite (64-bit)** to the SD
card. In the Imager settings, set a username and password, add your Wi-Fi and
enable SSH, so you can do the rest from your laptop with `ssh <user>@<name>.local`.

### 2. Make the buttons act as keys

Add to the end of `/boot/firmware/config.txt`:

```
dtoverlay=gpio-key,gpio=17,keycode=33,label="favorite"
dtoverlay=gpio-key,gpio=27,keycode=50,label="mode"
dtoverlay=gpio-key,gpio=22,keycode=31,label="strategy"
```

Keycode 33 is **F**, 50 is **M** and 31 is **S**, so you can also plug in a
USB keyboard and press F, M and S to test without any wiring.

### 3. Keep the console off the screen

In `/boot/firmware/cmdline.txt` (it is a single line; keep it that way),
change `console=tty1` to `console=tty3` and add to the end:

```
quiet logo.nologo vt.global_cursor_default=0
```

Also add this, with your screen's resolution, so the Pi always sets up the
screen (`/dev/fb0`), even if it is switched off or unplugged at boot:

```
video=HDMI-A-1:1920x1080M@60D
```

The `D` at the end forces the HDMI output on. Without it the program still
runs, but draws nothing until a screen is found; it checks again at every
slide.

Then turn off the login prompt on the screen:

```
sudo systemctl disable getty@tty1
```

### 4. Mount the USB stick

```
sudo mkdir /mnt/photos
```

Add this line to `/etc/fstab`:

```
LABEL=FRAME  /mnt/photos  auto  noauto,nofail,x-systemd.automount,x-systemd.device-timeout=5,noatime  0  0
```

The stick is mounted when the program first looks at it, and the Pi still
boots if the stick is missing.

### 5. Build and install

On the Pi (the build takes a few minutes on a Zero 2 W):

```
curl https://sh.rustup.rs -sSf | sh -s -- -y --profile minimal
. ~/.cargo/env
```

Copy this `slideshow/` folder to the Pi (for example
`scp -r slideshow <user>@<name>.local:`), then:

```
cd slideshow
cargo build --release
sudo cp target/release/slideshow /usr/local/bin/
sudo cp photos.conf /etc/photos.conf
sudo cp slideshow.service /etc/systemd/system/
sudo systemctl enable --now slideshow
```

Photos should appear. If not, `journalctl -u slideshow -e` shows why.

To build on a Mac instead, `cargo zigbuild --release --target
aarch64-unknown-linux-gnu` (with `cargo-zigbuild` and `zig` installed) makes
a binary you can copy over. There is no C code, so nothing else is needed.

### 6. Make it safe to unplug

Do this last, once everything works. Run `sudo raspi-config`, then
**Performance Options -> Overlay File System -> enable**, and make the boot
partition read-only when asked. The SD card is then never written to, so
pulling the power cannot corrupt it. (Turn it off again the same way if you
need to change something.)

**The cache:** with the overlay on, `/photos-cache` is written to RAM and
thrown away at every power-off, so every boot copies everything again (and
uses up memory). Put `cache_root` on a disk the overlay doesn't cover (for
example the SSD mounted at its own mount point in `/etc/fstab`), or leave
the overlay off.

The USB stick stays writable for favorites. Each change is flushed to the stick
right away.

## Using less power

The screen's backlight uses far more than the Pi does, so a smaller or dimmer
screen is the biggest saving. For the Pi itself, add to
`/boot/firmware/config.txt`:

```
dtoverlay=disable-bt
dtoverlay=disable-wifi
```

Add the Wi-Fi line only when you are finished, because it also ends SSH
access. A longer `SLIDE` time means fewer wake-ups.

## If something is wrong

- **"No photos found"**: the stick is not named `FRAME`, has no `photos/`
  folder, or holds no JPEGs. The stick is only read at start-up, so fix it,
  then unplug the frame and plug it back in.
- **A photo never shows up**: it couldn't be read and was skipped.
  `journalctl -u slideshow -e` lists each skipped file.
- **Blank screen**: check `ls /dev/fb0` exists. If it doesn't, the screen
  wasn't detected; add the `video=...D` setting from step 3.
  `journalctl -u slideshow -e` says "running headless" while there is no
  screen, and "Found /dev/fb0" once there is.
- **Stray text or a cursor over the photo**: recheck step 3.
- **Colours look banded**: the framebuffer is probably in 16-bit mode. Change
  the `video=` setting in `cmdline.txt` to `video=HDMI-A-1:1920x1080M-32@60D`
  (with your screen's resolution) to ask for 32-bit.
- **A button does nothing**: check the wiring goes to ground, then run
  `sudo apt install evtest && sudo evtest` to see if presses arrive.
