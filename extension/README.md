# Oxihaul for Firefox

Hands downloads over to Oxihaul. If Oxihaul can't take one, Firefox downloads it as usual.

These always stay with Firefox: `blob:` and `data:` links, forms that use `POST`, and private windows, unless you allow the extension there in Firefox's own add-on settings.

A small button appears on videos, except on copy-protected ones. Point at it to choose a format. It shows while a video is paused or the pointer moves over it, and never in full screen.

Right-click a page, a link or selected text to look for files there. Oxihaul shows what it found in a window of its own. Only then does the extension read the page, and it sends the links to Oxihaul on your computer, with the page's cookies in case you download something from there.

Hold **Alt** while clicking a link to leave that one download to Firefox.

## Trying it during development

1. Build everything: `cargo build --workspace`
2. Start `target/debug/oxihaul` once. It tells Firefox where the bridge is.
3. In Firefox, open `about:debugging#/runtime/this-firefox`.
4. Choose **Load Temporary Add-on…** and pick `extension/manifest.json`.

Firefox forgets a temporary add-on when it closes, so repeat steps 3 and 4 then.

## Testing with a real Firefox

`crates/app/tests/firefox.rs` starts Firefox with an empty profile and its own registration, so it never touches yours:

    cargo build --workspace
    cargo test -p oxihaul-app --test firefox -- --ignored downloads_go

`the_button` tries the menu on videos, with a stand-in for yt-dlp:

    cargo test -p oxihaul-app --test firefox -- --ignored the_button

`the_menu` looks for files on the five pages in `crates/grabber/tests/pages`:

    cargo test -p oxihaul-app --test firefox -- --ignored the_menu

The last test, `real_site`, downloads one file from the internet. Set `OXIHAUL_TEST_LINK` to its link and run it by itself.

Set `OXIHAUL_FIREFOX` to the program if Firefox isn't in its usual place.
