// Tells the background script what only the page knows about a clicked link.
"use strict";

// A scan also finds what the page loaded by itself. Firefox remembers only the first
// 250 files otherwise.
performance.setResourceTimingBufferSize(3000);

addEventListener(
  "click",
  (event) => {
    const link = event.composedPath()[0].closest?.("a[href]");
    if (!(link instanceof HTMLAnchorElement)) {
      return;
    }
    if (link.download) {
      const { href, download } = link;
      browser.runtime.sendMessage({ name: download, url: href }).catch(() => {});
    }
    // Holding Alt leaves one download to Firefox. Pages can't do that in the
    // user's name.
    if (!event.isTrusted || !event.altKey) {
      return;
    }
    // Firefox does nothing by itself for a link clicked with Alt. So click it
    // again without, as soon as the background script knows.
    event.preventDefault();
    event.stopImmediatePropagation();
    browser.runtime
      .sendMessage({ skip: true })
      .catch(() => {})
      .then(() => link.click());
  },
  true,
);
