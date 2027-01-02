<h1>
  <img src="crates/app/assets/icon.svg" alt="" width="36" height="36">
  Oxihaul
</h1>

[![CI](https://github.com/ItsGaiJ/oxihaul/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/ItsGaiJ/oxihaul/actions/workflows/ci.yml)
[![Licence: GPL-3.0-or-later](https://img.shields.io/badge/licence-GPL--3.0--or--later-blue)](LICENSE)
[![Windows 10 and 11](https://img.shields.io/badge/Windows-10%20%7C%2011-blue)](#requirements)

A small, native download manager for Windows, written in Rust. Oxihaul downloads files
over several connections, picks up where it stopped, and takes downloads over from
Firefox.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/window-dark.png">
  <img src="docs/window.png" alt="Oxihaul's window with a list of downloads, and its menu">
</picture>

## Features

- **Several connections per file**, 16 by default, and fewer by itself where a server
  doesn't allow that many. A connection that finishes early takes over half of the largest
  piece that is left.
- **Resumes after anything**: a lost connection, a crash or a restart. Oxihaul records
  progress only once the data is safely on disk, and checks that the file on the server
  is still the same. If a link has expired, paste a new one and the download continues
  from where it was.
- **Video and audio.** Point at the button next to a video in Firefox and choose a size and a
  file type, or only the sound: as the site has it, or as an MP3. This also works for many
  players that load a video piece by piece. Copy-protected video never works.
- **A link grabber.** Right-click a page in Firefox, or paste a link or a text, and
  choose from all the files in it. Filter them by group, type, size, name and site.
- **A queue**, with as many downloads at once as you like, and a speed limit for all of
  them together.
- **Categories** that sort files by type, each with its own folder.
- **Site rules** for the number of connections, and for sites that Firefox should keep.
- **A button in Firefox's toolbar** that stops Oxihaul from catching downloads, everywhere
  or only on one site.
- In English and French.

## Requirements

- Windows 10 or 11, 64-bit.
- Firefox 140 or later, to catch downloads. Oxihaul also works without it.

The code also builds for macOS and Linux and has automatic tests there, but there are no
packages for them yet.

## Installation

Get the latest version from the
[Releases page](https://github.com/ItsGaiJ/oxihaul/releases).

- **`oxihaul-<version>-setup.exe`** installs Oxihaul for your account. It doesn't need
  administrator rights.
- **`oxihaul-<version>-portable.zip`** runs from any folder and keeps its settings and
  its list of downloads there.

`SHA256SUMS.txt` on the same page holds the checksums. The programs aren't signed, so
Windows may show "Windows protected your PC". To go on, click **More info**, then
**Run anyway**.

To update, open **Settings**, then **About**, and choose **Check for updates**. Oxihaul
never looks for updates by itself.

### Firefox

Start Oxihaul once, so that Firefox can find it. Then open
[Oxihaul's page in Firefox's add-on store](https://addons.mozilla.org/firefox/addon/oxihaul/)
and choose **Add to Firefox**. Firefox keeps the extension up to date by itself.

Firefox then lists what the extension passes on: browsing activity, website activity and
website content. It all goes to Oxihaul on your own computer, as [Privacy](#privacy) explains.

The button in Firefox's toolbar turns catching on and off, for all sites or only for the one
you're on. While it's off, you can still right-click a link, a picture, a video or a sound
and choose **Oxihaul** to download it.

Hold **Alt** while clicking a link to leave that one download to Firefox. These always stay
with Firefox: `blob:` and `data:` links, forms that use `POST`, and private windows, unless
you allow the extension there. If Oxihaul can't take a download, Firefox downloads it as usual.

### Video

Videos need two free programs that do the work: [yt-dlp](https://github.com/yt-dlp/yt-dlp)
and [FFmpeg](https://ffmpeg.org), about 120 MB together. Open **Settings**, then **Video**,
and choose **Get them** once. A third one, [Deno](https://deno.com), is optional and finds
more formats on YouTube. Oxihaul gets them from their projects' releases on GitHub, and only
runs them if their checksums match.

Some players load nothing before the video plays. If Oxihaul finds nothing to download,
play the video for a moment and point at the button again.

Video sites change often. If one stops working, open **Settings**, then **Video**, and
update yt-dlp there. Videos that need an account don't work.

### Link grabber

In Firefox, right-click a page and choose **Find files on this page**. A link and selected
text have their own line there. Oxihaul reads the page as it is now, so it also sees links
made by scripts and files that the page loaded in the background. It looks at one page at
a time and never follows links by itself.

You can also open **Link grabber…** from the **…** menu and paste a list of links, one on
each line, or any other text with links. In a list of links, everything is ticked, except
what turns out to be a page or missing. A single page's address shows the files on that page.

It then asks the servers for the size of each file, a few at a time and without your
cookies. What you choose is downloaded at once or added to the queue.

Two options are off until you turn them on in **Settings**, and only work on Windows:

- The icon in the notification area can count the links you copy. Nothing opens; the
  icon's menu shows them when you want to see them.
- <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>F9</kbd> can open the link grabber with what you
  copied, from any program.

## Using it

Oxihaul lives in the notification area. Click its icon to open the window, and right-click
a download for everything you can do with it.

| Key | What it does |
| --- | --- |
| <kbd>Ctrl</kbd>+<kbd>V</kbd> or <kbd>Ctrl</kbd>+<kbd>N</kbd> | Add the link you copied |
| <kbd>Ctrl</kbd>+<kbd>V</kbd> with several links | Open them in the link grabber |
| <kbd>Space</kbd> | Pause or resume the chosen download |
| <kbd>Delete</kbd> | Remove it from the list |
| <kbd>Esc</kbd> | Close a question or a message |

**Quit** in the menu pauses all downloads and ends Oxihaul.

## Privacy

Oxihaul has no telemetry. It connects only to the servers of your downloads, and to GitHub
when you check for updates or get the programs for video. When you point at the button on a
video, yt-dlp asks its site for the formats, without your cookies. Until then, the
extension only remembers in memory what the players on open pages load. When you use the link
grabber, Oxihaul asks the servers of the files it found for their sizes, also without your
cookies.

If you let Oxihaul count copied links, it keeps them in memory only, and forgets them when
it ends. It ignores what password managers mark as secret.

Firefox sends the cookies for a link along with it, because many sites need them. They are
stored on your PC, sent only to that site, and deleted when the download finishes. The
[privacy policy](PRIVACY.md) lists everything that the extension passes on.

## Building from source

You need [Rust](https://rustup.rs) 1.95 or later. On Linux, you also need the development
files of fontconfig (`libfontconfig-dev` on Debian and Ubuntu).

```sh
cargo build --workspace --release
```

The programs are then in `target/release`: start `oxihaul`. To build the installer, see
[Windows packages](packaging/windows/README.md).

| Folder | What it holds |
| --- | --- |
| `crates/engine` | Downloads, resuming, the queue and the database |
| `crates/app` | The window and the tray icon, made with [Slint](https://slint.dev) |
| `crates/media` | Video and audio: gets and runs yt-dlp and FFmpeg |
| `crates/grabber` | Finds links in pages and texts, sorts them and asks about them |
| `crates/bridge` | The small program that Firefox talks to |
| `crates/protocol` | The messages between these programs |
| `crates/platform` | Everything that differs between systems |
| `crates/cli` | A command line for testing |
| `extension` | The Firefox extension |
| `tests/server` | A test server that misbehaves on purpose |
| `tests/stand-in` | Takes the place of yt-dlp in tests |

## Contributing

Bug reports, ideas, translations and code are welcome. For anything larger than a small
fix, please open an [issue](https://github.com/ItsGaiJ/oxihaul/issues) first.

Work happens on the `develop` branch, so open pull requests against it. `main` holds what
has been released. Before you open one, run what the automatic checks run:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked
cargo test --workspace --locked
cargo deny check
```

Code that differs between systems belongs in `crates/platform`; a test makes sure of it.
Translations are `.po` files in `crates/app/lang`.

## Licence

Copyright © 2026 ItsGaiJ. Oxihaul is free software under the
[GNU General Public License, version 3 or later](LICENSE).

The window uses the [Inter](https://github.com/rsms/inter) font, under the
[SIL Open Font License 1.1](crates/app/fonts/OFL.txt).
