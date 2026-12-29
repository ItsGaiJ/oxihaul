# Oxihaul: project plan

A native download manager for Windows, macOS and Linux, written in Rust with a Slint interface.

- **Licence:** GPLv3 or later
- **First release:** Windows 10 and 11, with Firefox
- **Next release:** macOS and Linux, with Firefox
- **Status:** stage 1 is finished on all three systems; stages 2 and 3 are finished on Windows, pass their tests on Linux, and wait for the automatic build on macOS
- **Last updated:** 29 December 2026

## 1. Goal

Oxihaul is one small app that:

- catches downloads instantly, like IDM
- stays as simple as Free Download Manager (FDM)
- finds every link and format on a page, like JDownloader 2

### Why build it

| App | Keep | Fix |
|---|---|---|
| **IDM** | Speed, easy resume, video button with a choice of formats | Paid, Windows only, one licence per PC, free updates can stop after three years |
| **FDM** | Easy to use, fast, free | Takes a few seconds to two minutes to start when Firefox sends it a download |
| **JDownloader 2** | Finds everything on a page, YouTube formats and sizes, audio listed separately | Scans every copied link and opens a window each time |

### Rules that don't change

1. No web technology in the desktop app: no Chromium, Tauri or webview.
2. Copying a link never opens a window.
3. Closing the window never stops a download.
4. No activation, no account, no PC limit, no tracking.
5. A download is never lost. If Oxihaul can't take it, the browser keeps it.
6. The code builds on Windows, macOS and Linux from the first commit, even while only Windows is released.

## 2. Scope

**Version 1: Windows and Firefox (stages 1 to 6)**

- HTTP and HTTPS downloads in segments, with crash-safe resume
- Tray app, download list, queue, categories, speed limits
- Firefox extension that catches downloads
- Video formats and audio-only downloads
- Link grabber on demand

**Version 2: macOS and Linux (stage 7)**

- The same features, with Firefox
- Native packages for each system

**Later (stage 8 and after)**

- Torrents and magnet links
- Archive extraction and scheduler
- Chrome and Edge
- FTP, file-host plugins, remote control

**Never**

- DRM-protected video

## 3. How it works

```text
Firefox extension
      |  native messaging (stdin/stdout)
      v
oxihaul-bridge
      |  local channel, current user only
      |  (named pipe on Windows, Unix socket on macOS and Linux)
      v
oxihaul
  |-- main thread:    Slint tray icon and windows
  |-- tokio threads:  download engine
  |-- database:       SQLite
  '-- child programs: yt-dlp, FFmpeg, JavaScript engine (optional)
```

- **One app process.** `oxihaul` starts at login with only a tray icon. Slint supports a tray icon with no window, and a visible tray icon keeps the app running.
- **Windows on demand.** The main window is created when opened and dropped when closed.
- **Single instance.** Starting the app a second time tells the first one to show its window, then exits.
- **The bridge is tiny.** Firefox starts it, so it must launch fast. It only passes messages along.
- **Child programs are separate processes.** If one crashes, the app keeps running.

### Project layout

```text
oxihaul/
|-- Cargo.toml            workspace
|-- LICENSE               GPLv3
|-- PLAN.md
|-- .github/workflows/    builds and tests on all three systems
|-- crates/
|   |-- engine/           downloads, resume, queue, limits, database
|   |-- platform/         everything that differs between systems
|   |   '-- src/
|   |       |-- lib.rs        shared functions the other crates call
|   |       |-- windows.rs
|   |       |-- macos.rs
|   |       '-- linux.rs
|   |-- protocol/         message types shared by app, bridge and CLI
|   |-- media/            runs yt-dlp and FFmpeg
|   |-- grabber/          finds and groups links
|   |-- torrent/          librqbit wrapper (stage 8)
|   |-- app/              Slint interface and tray
|   |-- bridge/           helper started by Firefox
|   '-- cli/              command line for testing
|-- extension/            Firefox add-on, the same on every system
|-- packaging/
|   |-- windows/          installer and portable version
|   |-- macos/            app bundle and disk image (stage 7)
|   '-- linux/            packages, desktop file and icons (stage 7)
'-- tests/server/         test server that misbehaves on purpose
```

`engine` must never depend on Slint or on any browser code. That keeps it testable alone and lets the interface change later.

### Platform rules

1. **All system-specific code lives in `platform`.** No other crate uses `cfg(windows)`, `cfg(unix)` or `target_os`. The only exceptions are build scripts and the line that hides the Windows console.
2. **Other crates call one shared function**, such as `platform::set_autostart(true)`, and never ask which system they're on.
3. **Missing features return an error, never a crash.** Until stage 7, macOS and Linux functions may return `Unsupported`, and the app hides that option.
4. **Paths use `Path` and `PathBuf`**, never text with fixed slashes.
5. **Every push builds and tests on Windows, macOS and Linux.** A failure on any of them blocks the change.

### What differs between systems

| Job | Windows | macOS | Linux |
|---|---|---|---|
| **Local channel** | Named pipe | Unix socket | Unix socket |
| **Settings and database** | `%APPDATA%` | `~/Library/Application Support` | `~/.config` and `~/.local/share` |
| **Start at login** | Registry `Run` key | Login item or launch agent | `~/.config/autostart` |
| **Bridge registration** | Registry key | JSON file in a Mozilla folder | JSON file in a Mozilla folder |
| **Starting the app from the bridge** | Special launch flag | Through `open`, in the background | New session, detached |
| **"Downloaded" mark** | `Zone.Identifier` | `com.apple.quarantine` | None; never make files executable |
| **Tray icon** | Always there | Menu bar | Depends on the desktop |
| **Packages** | Installer, portable zip | Signed disk image | `.deb`, `.rpm`, AppImage |

### Main libraries

| Need | Choice | Notes |
|---|---|---|
| Interface and tray | `slint` 1.19.1 or later | Fixes tray problems on all three systems |
| Async work | `tokio` | Runs outside the Slint thread |
| HTTP | `reqwest` with `rustls` | See the HTTP/1.1 note in section 4 |
| Database | `rusqlite`, bundled SQLite | One writer thread |
| Messages | `serde`, `serde_json` | |
| Local channel | `interprocess` | Named pipes and Unix sockets behind one interface |
| Standard folders | `directories` | |
| Start at login | `auto-launch` | |
| Notifications | `notify-rust` | Confirm Windows behaviour in stage 2 |
| Global hotkey | `global-hotkey` | Limited on Wayland, see section 7 |
| Clipboard | `arboard` | |
| Logs | `tracing` | Never log cookies or full private links |
| HTML parsing | `scraper` | For pasted page links |
| Torrents | `librqbit` | Stage 8 |

Use `interprocess`, `directories`, `auto-launch`, `notify-rust`, `global-hotkey` and `arboard` only inside `platform`, so any of them can be replaced in one place. Check the current version of each library when you add it.

## 4. Download engine

### Starting a download

1. Send the first request with `Range: bytes=0-` and treat it as the first segment. This avoids a separate test request and works with links that can only be used once.
2. Read the size, file name, `ETag` and `Last-Modified` from the answer.
3. If the server replies `206`, open more connections. If it replies `200`, it doesn't support ranges, so stay on one connection.
4. Reserve the disk space in a `.part` file.

Send `Accept-Encoding: identity`, so byte positions match the real file.

### Segments

- Default 8 connections per file, maximum 32, adjustable per site.
- When a connection finishes, it takes half of the largest remaining piece.
- Don't split pieces smaller than 1 MiB.
- Use HTTP/1.1 for segments. With HTTP/2, requests to one server usually share a single connection, which removes the benefit of splitting.

### Saving progress

The order matters. A crash must never leave a record that claims more than the disk holds.

1. Write the data to the `.part` file.
2. Flush it to disk.
3. Only then record the progress in SQLite.

Do this about once a second for each active file.

### Resuming

- Send `If-Range` with a strong `ETag`, or `Last-Modified` if there isn't one.
- `206` means the file is the same, so continue.
- `200` means the file changed or ranges stopped working. Ask before starting over.
- With neither value, compare the size and warn that the match isn't certain.

### Errors

| Problem | What to do |
|---|---|
| Connection drops, timeout, `5xx` | Retry with growing delays, from the last saved byte |
| `429` or `503` | Follow `Retry-After` and use fewer connections |
| `401`, `403`, `404`, `410` | Mark as "Link expired or refused" and offer to replace the link |
| Disk full | Pause everything on that disk and tell the user |

**Replacing a link:** the user pastes a new link or clicks it again in Firefox. If the size and `ETag` match, the download continues from the saved progress.

### Finishing

- Check the size, and the checksum if one was given.
- Flush, then rename `.part` to the final name.
- Add the system's "downloaded from the internet" mark on Windows and macOS, so their safety checks still work.
- Never open or run a finished file automatically.

### File names

- Use names that are safe on Windows on every system, so files can be copied between computers.
- Remove path separators, control characters and names Windows reserves, such as `CON` and `NUL`.
- Treat names that differ only in capitals as the same name.
- If the name exists, add ` (1)`, ` (2)` and so on.

### Download states

`Queued` -> `Connecting` -> `Downloading` -> `Finishing` -> `Done`

It can also be `Paused`, `Waiting to retry`, `Link expired` or `Failed`.

### Database tables

| Table | Holds |
|---|---|
| `downloads` | Link, page link, folder, file name, size, `ETag`, `Last-Modified`, state, category, dates |
| `segments` | Download, start, end, bytes safely written |
| `categories` | Name, folder, file extensions |
| `site_rules` | Site, maximum connections, never catch |
| `settings` | Name and value |

Keep a schema version in the database from the first release, so updates can migrate it.

## 5. Firefox extension and bridge

### Catching a download

1. The extension watches response headers and spots downloads by `Content-Disposition` or file type.
2. It sends the link, page link, cookies, user agent and suggested name to Oxihaul.
3. It cancels the browser's download **only after** Oxihaul confirms it accepted it. Oxihaul confirms once the server has given it the same file, so a link that works only once stays with the browser.
4. If there's no answer in time, Firefox downloads the file as usual.
5. Unless "Start downloads without asking" is on, a small window then asks whether to keep the file, and where. It downloads in the meantime, because Firefox has already let go of it. If another folder is chosen, the finished file moves there.

Leave these to Firefox: `blob:` and `data:` links, form downloads that use `POST`, and private windows unless the user allows them.

Hold Alt while clicking to skip Oxihaul for one download. Sites and file types can be excluded in settings.

### Registering the bridge

Each system needs a small JSON manifest that names the bridge and the extension allowed to use it.

| System | Where Firefox looks, for the current user |
|---|---|
| **Windows** | Registry key `HKEY_CURRENT_USER\Software\Mozilla\NativeMessagingHosts\oxihaul`, holding the path to the manifest |
| **macOS** | `~/Library/Application Support/Mozilla/NativeMessagingHosts/oxihaul.json` |
| **Linux** | `~/.mozilla/native-messaging-hosts/oxihaul.json` |

On macOS and Linux, the path to the bridge inside the manifest must be absolute. The app should check the registration at every start and repair it if the app has moved.

### Details that cause trouble

- **Message format:** each message is UTF-8 JSON with a 32-bit length in front, in native byte order. The app can send at most 1 MB per message, so split long lists.
- **Windows, starting the app:** Firefox kills the bridge together with anything it started. The bridge must launch Oxihaul with `CREATE_BREAKAWAY_FROM_JOB`, or the app will close with the browser. Test the same case on macOS and Linux.
- **Linux, Firefox as a Snap or Flatpak:** these versions are sandboxed and can't start the bridge directly. They depend on a system portal or proxy, and the user may have to approve it. Test the Ubuntu Snap version early in stage 7.
- **Socket path length:** macOS and Linux limit Unix socket paths to about 100 characters. Use a short folder.
- **Blank tab:** a Firefox bug report describes a blank page after an extension cancels a download. Test links that open in a new tab.
- **Signing:** normal Firefox only installs extensions signed by Mozilla. During development, load it temporarily from `about:debugging`.

### Messages

| Message | Purpose |
|---|---|
| `hello` | Exchange protocol versions |
| `add_download` | Take one file |
| `add_many` | Take a selected list |
| `list_formats` | Get formats for a video page |
| `start_media` | Download a chosen format |
| `scan_page` | Send the links found on a page to the link grabber |
| `replace_link` | Give an expired download a new link |

## 6. Video and audio

- The extension shows a small button when a page has a video.
- Pointing at the button asks `yt-dlp` for the formats. The result is kept for a few minutes, so the menu opens faster the second time.
- The menu shows resolution, file type and size, with **audio only** as a separate group.
- Audio only keeps the original audio, with no quality loss. Converting to MP3 is optional.
- `yt-dlp` does the downloading in version 1, and Oxihaul reads its progress. FFmpeg joins separate video and audio.

**Helper programs**

- They're downloaded on first use from their official releases, and their checksums are verified.
- Choose the right build for the system and processor (Intel/AMD or ARM). Keep that list in one table in the code.
- On Linux, also accept copies already installed on the system.
- `yt-dlp` updates separately from Oxihaul, because video sites change often.
- YouTube needs a JavaScript engine. `yt-dlp` recommends Deno (2.3.0 or later) and enables only that by default. QuickJS also works with `--js-runtimes`, but versions before 2025-4-26 can take several minutes.
- This engine is an optional download. The rest of the app works without it.
- Pass arguments as a list, never through a shell, and put `--` before the link.

## 7. Link grabber

**Ways to start it**

- Right-click a page, a link or selected text in Firefox
- Press a hotkey
- Paste into the link grabber window

**Clipboard:** off by default. If turned on, the tray icon shows a silent count of copied links. It never opens a window.

**Linux with Wayland:** apps often can't read the clipboard in the background or register global hotkeys. Treat both as optional there. The right-click menu and paste must always work.

**What it finds:** links, images, video, audio, documents, archives, styles, scripts, fonts, and files the page loaded in the background. The extension reads the live page, so it also sees links created by scripts.

**Results**

- Grouped into video, audio, images, archives, documents, web assets and other
- Filter by type, size, name or site
- Size and availability checked a few at a time, to avoid overloading the site
- Duplicates removed
- One page at a time in version 1, with no automatic crawling

## 8. Interface

| Window | Contents |
|---|---|
| **Main** | Categories on the left, download list, buttons for add, pause, resume and delete, total speed |
| **Add download** | Link, folder, category, start now or queue |
| **Formats** | For video links pasted into the app |
| **Link grabber** | Groups, filters, select all, download selected |
| **Settings** | General, connections, categories, browser, video, about |
| **Tray menu** | Open, add link, pause all, resume all, speed limit, quit |

**Slint notes**

- Slint runs on the main thread. Engine updates reach it through `slint::invoke_from_event_loop`.
- Send progress as one batch, 4 or 5 times a second, not once for each piece of data.
- Update only the rows that changed.
- The tray icon and the windows don't share Slint globals. Both read their state from the engine.
- As of December 2026, Slint's docs and changelog list no support for links dragged in from other apps, so use paste and the extension.
- The GPLv3 option doesn't require a visible Slint credit.

**Tray differences**

- **Windows:** left-click opens the window and right-click opens the menu.
- **macOS:** clicking always opens the menu when there is one, so "Open" must be the first item.
- **Linux:** the desktop must support StatusNotifierItem. GNOME needs an extension such as AppIndicator.
- **No tray available:** the app must still work. Keep it running without a window, and show the window when the user starts Oxihaul again. Don't rely on the tray icon to keep the app alive in this case.

Use Command instead of Control for keyboard shortcuts on macOS.

## 9. Build stages

Stages 1 to 6 are finished and tested on Windows. macOS and Linux only need to build and pass the automatic tests until stage 7.

### Stage 1: engine and command line

- [x] Create the workspace, licence file and folder layout from section 3
- [x] Create the `platform` crate with files for all three systems
- [x] Set up automatic builds and tests on Windows, macOS and Linux
- [x] Build the test server
- [x] Download on one connection
- [x] Add segments and splitting
- [x] Save progress and resume
- [x] Handle errors, retries and replaced links
- [x] Add global and per-download speed limits
- [x] Add the command line: `add`, `list`, `pause`, `resume`, `remove`

**Done when:** a download is killed at random moments 50 times, resumed each time, and the finished file matches its checksum. This test passes on all three systems.

### Stage 2: tray app

- [x] Tray icon and menu, single instance, start at login
- [x] Main window with a basic list, its own title bar and a right-click menu
- [x] Notifications

**Done when:** opening and closing the window 20 times doesn't disturb a running download on Windows, and the app builds on all three systems.

### Stage 3: Firefox

- [x] Bridge, local channel and registration
- [x] Extension that catches downloads
- [x] Safe fallback when the app doesn't answer

**Done when:** a click starts the download in under a second with the window closed, and closing Firefox doesn't close Oxihaul.

### Stage 4: daily use

- [ ] Queue, categories, site rules, settings
- [ ] Windows installer and portable version

**Done when:** you've used it instead of FDM for a week. This is a good time to make the repo public.

### Stage 5: video

- [ ] Helper program downloads and updates
- [ ] Video button and format menu
- [ ] Audio only

**Done when:** a video and an audio-only file both download and play, and cancelling leaves no stray files.

### Stage 6: link grabber

- [ ] Page scan from the extension
- [ ] Results window with groups and filters
- [ ] Optional silent clipboard counter

**Done when:** on five test pages it finds what JDownloader finds, and nothing pops up while copying links. **Release version 1 for Windows and Firefox.**

### Stage 7: macOS and Linux

- [ ] Replace every remaining `Unsupported` in `platform`
- [ ] Register and test the bridge with Firefox on both systems
- [ ] Test Firefox as a normal package, a Snap and a Flatpak on Linux
- [ ] Test the tray on macOS, KDE and GNOME, and with no tray at all
- [ ] Test Wayland and X11
- [ ] macOS: Intel and Apple Silicon builds, signing and notarization
- [ ] Linux: `.deb`, `.rpm` and AppImage

**Done when:** the "Done when" tests of stages 2 to 6 pass on macOS and on two Linux desktops. **Release version 2.**

### Stage 8: extras

- [ ] Torrents
- [ ] Archive extraction
- [ ] Scheduler
- [ ] Chrome and Edge

**Done when:** each feature works on all three systems without slowing startup.

## 10. Testing

The test server must be able to:

- refuse range requests
- drop the connection at a chosen byte
- slow down each connection
- answer `429` with `Retry-After`
- change the file or its `ETag` between requests
- expire a link
- lie about the file size

Run these on every push, on Windows, macOS and Linux:

- formatting, lints and tests
- a dependency licence check
- a check that system-specific code appears only in `platform`

**Targets to measure on Windows first**

| What | Target |
|---|---|
| Click in Firefox to first byte | Under 1 second |
| Memory in the tray with no window | Under 50 MB |
| Processor use when idle | Close to 0% |

Measured in stage 2 on Windows 10: 19 MB with only the tray icon, 29 MB while downloading, and no processor use when idle.

Measured in stage 3 on Windows 10 with Firefox 162 and a server on the same computer: 0.4 to 0.9 seconds from the click to the first byte, with the window closed.

## 11. Security and privacy

- The local channel accepts only the current user, on every system.
- Accept only `http`, `https` and, later, `magnet` links.
- Never send cookies to a different site after a redirect.
- Keep cookies only as long as the download needs them.
- Treat every file name and message from the browser as untrusted.
- Verify helper programs and app updates before running them.

## 12. Risks

| Risk | Plan |
|---|---|
| Video sites change and downloads break | Update `yt-dlp` separately from the app |
| Sites refuse download tools with `403` | Send the same cookies, page link and user agent as the browser |
| Windows habits leak into shared code | Keep system code in `platform` and build on all three systems from the first commit |
| Sandboxed Firefox on Linux can't reach the bridge | Test the Snap version early in stage 7 and explain the permission in the setup window |
| Some Linux desktops have no tray | The app works fully without one |
| macOS warns about unsigned apps | Sign and notarize, or document how to open the app |
| Chrome no longer lets normal extensions block requests | Use its downloads feature instead, and accept small differences |
| Chrome Web Store rejects YouTube support | Leave YouTube out of the published Chrome version |
| The project grows too large | Finish stages in order; stage 4 is already useful alone |

Users are responsible for having the right to download what they choose. Some sites' terms forbid it.

## 13. Licensing

- Oxihaul is GPLv3 or later, like Okhre Stack, so code can move between the two.
- `slint` is used under its GPLv3 option.
- The other main libraries have permissive licences that work with GPLv3.
- Code borrowed from MIT projects must keep its copyright notice.
- `yt-dlp` and FFmpeg stay separate programs under their own licences.

## 14. Still to decide

- [x] "GPLv3 only" or "GPLv3 or later" (match your other tool): **GPLv3 or later**
- [x] Reuse the theme or structure of your existing Slint tool? **Yes: Okhre Stack's colours and controls, in its default style only, with the window as small as possible**
- [ ] Trademark and web domain check for the name before going public
- [ ] Before stage 7: pay for an Apple developer account to sign the macOS app, or ship it unsigned?
- [ ] Before stage 7: which Mac and Linux computers will you test on?

## 15. References

- Slint tray icon: https://docs.slint.dev/latest/docs/slint/reference/window/systemtrayicon/
- Slint changelog: https://github.com/slint-ui/slint/blob/master/CHANGELOG.md
- Slint licences: https://github.com/slint-ui/slint/blob/master/LICENSE.md
- Slint with async code: https://docs.rs/slint/latest/slint/fn.spawn_local.html
- Firefox native messaging: https://developer.mozilla.org/en-US/docs/Mozilla/Add-ons/WebExtensions/Native_messaging
- Firefox manifest locations: https://developer.mozilla.org/en-US/docs/Mozilla/Add-ons/WebExtensions/Native_manifests
- Firefox native messaging in Snap and Flatpak: https://firefox-source-docs.mozilla.org/toolkit/components/extensions/webextensions/native-messaging-portal-design.html
- Firefox blank tab report: https://bugzilla.mozilla.org/show_bug.cgi?id=1628967
- `yt-dlp` and JavaScript engines: https://github.com/yt-dlp/yt-dlp/wiki/EJS
- `librqbit`: https://github.com/ikatson/rqbit
- RDM, a Rust download manager with a native interface (MIT): https://github.com/canmi21/rdm
- Fluxa, a useful example of the bridge and named pipe design (MIT): https://github.com/STJAMI/fluxa
