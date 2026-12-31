// Collects every link that a page has now, also those that scripts made. It runs
// only when someone asks for it in the menu.
//
// Oxihaul decides what is a file. Everything found in a text goes there as it is,
// because it knows the ways in which scripts write links.
"use strict";

/**
 * Gives a list of `{url, place, name}`. With `selected`, only what is selected.
 *
 * The page may run this file several times, so it only holds functions.
 */
function oxihaulScan(selected) {
  const LONGEST = 8192;
  const MOST = 10_000;
  /** What can stand in the middle of a link. */
  const JOINED = new Set(["wbr", "b", "i", "u", "s", "em", "strong", "span", "font"]);
  /** A link in a text, with the sign before it. */
  const LINKS =
    /.?(?:h(?:tt|xx)ps?(?::|%3A|%253A|\\u003A|\\x3A)(?:\/|\\\/|%2F|%252F|\\u002F|\\x2F)|www\.|aHR0c)[^\s"<>]{0,4096}/gis;
  /** Links in markup that is part of a script or a comment. */
  const MARKUP = /\b(?:href|src|poster|data-[\w-]+)\s*=\s*\\?["']([^"'\\<>\s]+)/gi;
  const STYLES = /url\(\s*["']?([^"')]+)|@import\s+["']([^"']+)/gi;
  const LOADED = {
    img: "image",
    image: "image",
    video: "video",
    audio: "audio",
    iframe: "link",
  };

  const found = new Map();
  const add = (url, place, name) => {
    const key = `${place} ${url}`;
    if (url.length <= LONGEST && found.size < MOST && !found.has(key)) {
      found.set(key, { url, place, name: name || undefined });
    }
  };
  const link = (value, place, name) => {
    if (!value || value.trim() === "" || value.trim().startsWith("#")) {
      return;
    }
    let url;
    try {
      url = new URL(value, document.baseURI);
    } catch {
      return;
    }
    if (url.protocol === "http:" || url.protocol === "https:") {
      add(url.href, place, name);
    }
  };
  const text = (value) => {
    for (const [piece] of value.matchAll(LINKS)) {
      add(piece, "text");
    }
  };
  const script = (value) => {
    for (const match of value.matchAll(MARKUP)) {
      link(match[1], "text");
    }
    text(value);
  };
  const style = (value) => {
    for (const match of value.matchAll(STYLES)) {
      link(match[1] ?? match[2], "asset");
    }
  };
  /** A list such as `a.jpg 1x, b.jpg 2x`. */
  const pictures = (list) => {
    // Links can hold commas, but not at their end.
    for (const [, url] of list.matchAll(/[\s,]*(\S*[^\s,])(?:,|\s[^,]*|$)/g)) {
      link(url, "image");
    }
  };

  const placeOf = (element) => {
    switch (element.localName) {
      case "img":
      case "image":
      case "input":
        return "image";
      case "video":
      case "audio":
        return element.localName;
      case "source": {
        const parent = element.parentElement?.localName;
        return parent === "video" || parent === "audio" ? parent : "image";
      }
      case "script":
      case "track":
        return "asset";
      case "link":
        if (/icon/i.test(element.rel)) {
          return "image";
        }
        if (/dns-prefetch|preconnect/i.test(element.rel)) {
          return undefined;
        }
        return /style|load|manifest/i.test(element.rel) ? "asset" : "link";
      default:
        return "link";
    }
  };

  const looksLikeLink = (value) =>
    /^\s*(?:https?:\/\/|\/|\.\.?\/)[^\s{}<>"]*\s*$/i.test(value) ||
    /^\s*[^\s{}<>"?#]*\.[a-z0-9]{2,5}(?:[?#][^\s{}<>"]*)?\s*$/i.test(value);

  const meta = (element, value) => {
    const name = element.getAttribute("property") ?? element.name ?? "";
    const kind = /^(?:og|twitter):(image|video|audio)(?::(?:url|secure_url|src))?$/i.exec(name);
    if (kind) {
      link(value, kind[1].toLowerCase());
    } else {
      text(value);
    }
  };

  const read = (element) => {
    const tag = element.localName;
    const place = placeOf(element);
    if (!place) {
      return;
    }
    for (const { name, value } of element.attributes) {
      if (name === "href") {
        if (tag !== "base") {
          link(value, place, element.getAttribute("download"));
        }
      } else if (name === "src" || name === "xlink:href") {
        link(value, place);
      } else if (name === "poster" || name === "background") {
        link(value, "image");
      } else if (name === "data" && tag === "object") {
        link(value, "link");
      } else if (/^(?:(?:image|data-(?:lazy-)?)?srcset)$/.test(name)) {
        pictures(value);
      } else if (name === "action" && tag === "form") {
        // Opening the link of another form does something else than sending it.
        if (!/^\s*post\s*$/i.test(element.getAttribute("method") ?? "")) {
          link(value, "link");
        }
      } else if (name === "content" && tag === "meta") {
        meta(element, value);
      } else if (name === "style") {
        style(value);
      } else if (name.startsWith("data-") && looksLikeLink(value)) {
        link(value, place);
      } else {
        text(value);
      }
    }
    // What the browser chose, or a script set.
    link(element.currentSrc, place);
  };

  const parts = [];
  const visit = (root, wanted) => {
    const walker = document.createTreeWalker(root, NodeFilter.SHOW_ALL);
    for (let node = walker.currentNode; node; node = walker.nextNode()) {
      if (!wanted(node)) {
        continue;
      }
      if (node.nodeType === Node.ELEMENT_NODE) {
        if (!JOINED.has(node.localName)) {
          parts.push("\n");
        }
        read(node);
        const shadow = node.openOrClosedShadowRoot;
        if (shadow) {
          visit(shadow, wanted);
          parts.push("\n");
        }
      } else if (node.nodeType === Node.COMMENT_NODE) {
        script(node.data);
      } else if (node.nodeType === Node.TEXT_NODE) {
        const parent = node.parentNode?.localName;
        if (parent === "script" || parent === "noscript") {
          script(node.data);
        } else if (parent === "style") {
          style(node.data);
        } else {
          const before = node.previousSibling;
          if (before?.nodeType === Node.ELEMENT_NODE && !JOINED.has(before.localName)) {
            parts.push("\n");
          }
          parts.push(node.data);
        }
      }
    }
  };

  if (selected) {
    const selection = getSelection();
    const ranges = [];
    for (let at = 0; at < (selection?.rangeCount ?? 0); at += 1) {
      ranges.push(selection.getRangeAt(at));
    }
    // What lies around the whole selection doesn't belong to it, except the link
    // that a selected word is in.
    const wanted = (node) =>
      ranges.some(
        (range) =>
          !range.collapsed &&
          range.intersectsNode(node) &&
          (node.localName === "a" || !node.contains(range.commonAncestorContainer)),
      );
    if (ranges.length > 0) {
      visit(document, wanted);
    }
    // One link can be selected only in part, and then the rest doesn't count.
    parts.length = 0;
    parts.push(selection?.toString() ?? "");
  } else {
    visit(document, () => true);
    for (const { name, initiatorType } of performance.getEntriesByType("resource")) {
      link(name, LOADED[initiatorType] ?? "asset");
    }
  }
  text(parts.join(""));
  return [...found.values()];
}
