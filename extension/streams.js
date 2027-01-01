// Remembers what video players load, because many of them don't play a file with a
// link of its own. They load a list of pieces, or parts of a file, one by one.
//
// Nothing of it is stored or leaves this script, until someone opens the menu of a
// video on that page.
"use strict";

const oxihaulStreams = (() => {
  /** Most things to remember for one frame. The oldest ones go first. */
  const MOST = 40;
  /** Most of them to tell Oxihaul about. */
  const MOST_TOLD = 16;
  /** How many links show what changes between them: the first and the last ones. */
  const SAMPLES = 12;
  const LONGEST_LINK = 8_000;
  /** Some players load the next video a little before they show it. */
  const AHEAD = 5_000;

  const LOADED = {
    urls: ["http://*/*", "https://*/*"],
    types: ["xmlhttprequest", "object", "other"],
  };
  const FRAMES = { urls: LOADED.urls, types: ["main_frame", "sub_frame"] };

  const LISTS = new Set([
    "application/dash+xml",
    "application/mpegurl",
    "application/vnd.apple.mpegurl",
    "application/vnd.ms-sstr+xml",
    "application/x-mpegurl",
    "audio/mpegurl",
    "audio/x-mpegurl",
  ]);
  const LIST_NAMES = /\.(m3u8|mpd|ism[lv]?\/manifest)$/i;
  /** What servers say when they don't know the type. */
  const UNKNOWN = new Set(["", "application/octet-stream", "binary/octet-stream"]);
  const PIECE_NAMES = /\.(ts|m4[asv]|mp4|mp4[av]|cmf[av]|webm|aac|mp3|mpg|mkv)$/i;

  /** By the number of the tab: `{ since, frames, told }`. */
  const tabs = new Map();
  /** The headers of requests without an answer. */
  const asked = new Map();

  const value = (headers, name) =>
    headers?.find((one) => one.name.toLowerCase() === name)?.value;

  function usualReferer(page) {
    return /^https?:/.test(page ?? "") ? `${new URL(page).origin}/` : undefined;
  }

  function tabOf(id) {
    if (!tabs.has(id)) {
      tabs.set(id, { since: 0, frames: new Map() });
    }
    return tabs.get(id);
  }

  function frameOf(tab, id) {
    const { frames } = tabOf(tab);
    if (!frames.has(id)) {
      frames.set(id, { isProtected: false, found: new Map() });
    }
    return frames.get(id);
  }

  /** What an answer is to a player, and a key that its other parts share. */
  function recognize({ url, statusCode, responseHeaders }) {
    const type = (value(responseHeaders, "content-type") ?? "")
      .split(";")[0]
      .trim()
      .toLowerCase();
    const { pathname } = new URL(url);
    if (LISTS.has(type) || (LIST_NAMES.test(pathname) && type !== "text/html")) {
      return { kind: "playlist", key: url };
    }
    const isMedia =
      /^(video|audio)\//.test(type) ||
      type === "application/mp4" ||
      (UNKNOWN.has(type) && PIECE_NAMES.test(pathname));
    if (!isMedia) {
      return undefined;
    }
    const range = /^bytes (\d+)-(\d+)\/(\d+|\*)$/.exec(
      value(responseHeaders, "content-range") ?? "",
    );
    if (statusCode === 206 && range) {
      const [first, last, all] = range.slice(1).map(Number);
      // Some players ask for all of a piece this way.
      if (first !== 0 || last + 1 !== all) {
        // A random number only keeps the browser from using an old answer.
        const key = `file ${url.replace(/=0?\.\d+(?=&|$)/g, "=")}`;
        return { kind: "file", key, size: all || undefined };
      }
    }
    const length = Number.parseInt(value(responseHeaders, "content-length"), 10);
    // The links of pieces differ in their numbers.
    return { kind: "pieces", key: url.replace(/\d+/g, "#"), size: length || undefined };
  }

  function remember(response) {
    const { requestId, method, statusCode, tabId, frameId, url, documentUrl } = response;
    const headers = asked.get(requestId);
    asked.delete(requestId);
    const isThere = method === "GET" && (statusCode === 200 || statusCode === 206);
    if (!isThere || tabId === browser.tabs.TAB_ID_NONE || url.length > LONGEST_LINK) {
      return;
    }
    const seen = recognize(response);
    if (!seen) {
      return;
    }
    const { found } = frameOf(tabId, frameId);
    const known = found.get(seen.key);
    if (!known) {
      found.set(seen.key, {
        at: Date.now(),
        kind: seen.kind,
        links: [url],
        size: seen.size,
        // Exactly what Firefox told this server. An answer from its own memory has
        // no headers, so then it's what Firefox usually says.
        referer: headers ? value(headers, "referer") : usualReferer(documentUrl),
        origin: value(headers, "origin"),
        user_agent: value(headers, "user-agent") ?? navigator.userAgent,
      });
      if (found.size > MOST) {
        found.delete(found.keys().next().value);
      }
    } else if (known.kind === "pieces" && !known.links.includes(url)) {
      known.links.push(url);
      if (known.links.length > 2 * SAMPLES) {
        known.links.splice(SAMPLES, 1);
      }
    }
  }

  browser.webRequest.onSendHeaders.addListener(
    ({ requestId, method, tabId, requestHeaders }) => {
      if (method === "GET" && tabId !== browser.tabs.TAB_ID_NONE) {
        asked.set(requestId, requestHeaders);
      }
    },
    LOADED,
    ["requestHeaders"],
  );
  browser.webRequest.onResponseStarted.addListener(remember, LOADED, ["responseHeaders"]);
  browser.webRequest.onErrorOccurred.addListener(({ requestId }) => asked.delete(requestId), LOADED);

  // Another page begins with nothing.
  browser.webRequest.onResponseStarted.addListener(({ type, tabId, frameId }) => {
    if (type === "main_frame") {
      tabs.delete(tabId);
    } else {
      tabs.get(tabId)?.frames.delete(frameId);
    }
  }, FRAMES);
  browser.tabs.onRemoved.addListener((id) => tabs.delete(id));
  // Some sites go to the next video without loading another page.
  browser.tabs.onUpdated.addListener(
    (id, { url }) => {
      if (url && tabs.has(id)) {
        tabs.get(id).since = Date.now();
      }
    },
    { properties: ["url"] },
  );

  /** What was loaded for the video that began at `since`, if that is known. */
  function choose(tab, frameId, since) {
    const own = tab.frames.get(frameId);
    const frames = own?.found.size ? [own] : [...tab.frames.values()];
    const all = frames.flatMap(({ isProtected, found }) =>
      // A list says itself whether its video can be copied.
      [...found.values()].filter(({ kind }) => !isProtected || kind === "playlist"),
    );
    const start = Math.max(tab.since, since ?? 0) - AHEAD;
    const recent = all.filter(({ at }) => at >= start);
    return (recent.length > 0 ? recent : all)
      .sort((a, b) => a.at - b.at)
      .slice(-MOST_TOLD)
      .map(({ at, ...stream }) => ({ ...stream, links: [...stream.links] }));
  }

  return {
    /**
     * What Oxihaul should know about the players in a frame, or in the whole tab.
     * `again` gives the same answer as the last time, for a choice from that list.
     */
    of(tabId, frameId, since, again) {
      const tab = tabs.get(tabId);
      if (!tab) {
        return [];
      }
      const last = tab.told?.frameId === frameId ? tab.told : undefined;
      if (again && last) {
        return last.streams;
      }
      const streams = choose(tab, frameId, since);
      const key = streams.map(({ links }) => links[0]).join("\n");
      // Oxihaul knows that one already, and more samples say nothing new.
      if (last?.key !== key || last.isShort) {
        const isShort = streams.some(({ kind, links }) => kind === "pieces" && links.length < 3);
        tab.told = { frameId, key, streams, isShort };
      }
      return tab.told.streams;
    },
    /** The video in this frame is copy-protected. */
    protect(tabId, frameId) {
      frameOf(tabId, frameId).isProtected = true;
    },
  };
})();
