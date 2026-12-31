// Shows a small button on videos, and a menu with what can be downloaded.
//
// The page can't see or change any of it: everything is in a closed shadow
// root, and only real clicks count.
"use strict";

(() => {
  /** Smaller ones are mostly previews and advertisements. */
  const SMALLEST = { width: 200, height: 120 };
  const BUTTON = 28;
  const EDGE = 8;
  const MENU_WIDTH = 220;
  /** Passing over the button doesn't count as pointing at it. */
  const POINTING = 200;
  /** How long the menu stays when the pointer leaves it. */
  const LEAVING = 500;
  /** How long the button stays while nothing moves over a running video. */
  const RESTING = 2500;
  /** How often to ask how far the programs are. */
  const ASKING = 700;

  const text = (name, ...values) => browser.i18n.getMessage(name, values);

  const STYLE = `
    :host { all: initial; }
    * { box-sizing: border-box; }
    .root {
      --window: #f6f2ee; --popup: #fff; --border: #3c230f1f; --text: #1f1712;
      --muted: #66554a; --hover: #3c230f12; --accent: #a34e0a;
      --on-accent: #fff; --bad: #9c2417;
      position: fixed; z-index: 2147483647; color: var(--text);
      font: 500 12px/16px Inter, "Segoe UI", system-ui, sans-serif;
      user-select: none; -moz-user-select: none;
    }
    @media (prefers-color-scheme: dark) {
      .root {
        --window: #1d1713; --popup: #2a221c; --border: #fff5eb1f;
        --text: #f5ede6; --muted: #b8aa9c; --hover: #fff5eb17;
        --accent: #f28c28; --on-accent: #1c1410; --bad: #ff9485;
      }
    }
    button { font: inherit; color: inherit; border: 0; margin: 0; cursor: pointer; }
    button:focus-visible { outline: 2px solid var(--accent); outline-offset: -2px; }
    .open {
      display: flex; align-items: center; justify-content: center;
      width: ${BUTTON}px; height: ${BUTTON}px; padding: 0; margin-left: auto;
      border-radius: 8px; background: var(--window);
      border: 1px solid var(--border); box-shadow: 0 1px 4px #0005;
    }
    .open svg { width: 16px; height: 16px; stroke: var(--accent); }
    .menu {
      width: ${MENU_WIDTH}px; margin-top: 4px; padding: 4px; overflow-y: auto;
      border-radius: 8px; background: var(--popup);
      border: 1px solid var(--border); box-shadow: 0 4px 16px #0004;
    }
    .group { padding: 4px 8px 2px; color: var(--muted); font-size: 11px; }
    .group:not(:first-child) {
      margin-top: 4px; padding-top: 6px; border-top: 1px solid var(--border);
    }
    .item {
      display: flex; gap: 8px; width: 100%; padding: 4px 8px;
      border-radius: 6px; background: none; text-align: left;
    }
    .item:hover, .item:focus-visible { background: var(--hover); }
    .item span:first-child { flex: 1; }
    .item span + span { color: var(--muted); }
    .note { padding: 4px 8px; overflow-wrap: anywhere; }
    .bad { color: var(--bad); }
    .main {
      display: block; margin: 4px 8px; padding: 4px 12px; border-radius: 8px;
      background: var(--accent); color: var(--on-accent); font-weight: 600;
    }
  `;

  let host;
  let root;
  let open;
  let menu;
  /** The video that the button is on. */
  let video;
  let pointer = { x: -1, y: -1, at: 0 };
  let hiding;
  let pointing;
  let leaving;
  /** Goes up whenever the menu closes, so late answers are left out. */
  let round = 0;
  let planned = false;

  function make(tag, className, content) {
    const element = document.createElement(tag);
    element.className = className;
    if (content) {
      element.textContent = content;
    }
    return element;
  }

  function onReal(element, type, act) {
    element.addEventListener(type, (event) => {
      // The page shouldn't react to what happens in here.
      event.stopPropagation();
      if (event.isTrusted) {
        act(event);
      }
    });
  }

  function build() {
    host = document.createElement("div");
    const shadow = host.attachShadow({ mode: "closed" });
    const style = document.createElement("style");
    style.textContent = STYLE;
    root = make("div", "root");
    open = make("button", "open");
    open.type = "button";
    open.title = text("button");
    open.setAttribute("aria-label", text("button"));
    const drawing = "http://www.w3.org/2000/svg";
    const icon = document.createElementNS(drawing, "svg");
    icon.setAttribute("viewBox", "0 0 16 16");
    const path = document.createElementNS(drawing, "path");
    path.setAttribute("d", "M8 2v8M4.5 7 8 10.5 11.5 7M3 13.5h10");
    path.setAttribute("fill", "none");
    path.setAttribute("stroke-width", "1.75");
    path.setAttribute("stroke-linecap", "round");
    path.setAttribute("stroke-linejoin", "round");
    icon.append(path);
    open.append(icon);
    root.append(open);
    shadow.append(style, root);

    onReal(root, "pointerenter", () => clearTimeout(leaving));
    onReal(root, "pointerleave", () => {
      clearTimeout(pointing);
      clearTimeout(leaving);
      leaving = setTimeout(close, LEAVING);
    });
    onReal(open, "pointerenter", () => {
      clearTimeout(pointing);
      pointing = setTimeout(show, POINTING);
    });
    onReal(open, "click", show);
    onReal(root, "keydown", (event) => {
      if (event.key === "Escape") {
        close();
      }
    });
    for (const type of ["pointerdown", "pointerup", "mousedown", "mouseup", "dblclick", "keyup"]) {
      onReal(root, type, () => {});
    }
  }

  function fits(element) {
    const box = element.getBoundingClientRect();
    return (
      box.width >= SMALLEST.width &&
      box.height >= SMALLEST.height &&
      box.bottom > BUTTON &&
      box.top < innerHeight - BUTTON &&
      box.right > BUTTON &&
      box.left < innerWidth - BUTTON &&
      // Copy-protected.
      !element.mediaKeys &&
      Boolean(element.currentSrc || element.src || element.srcObject) &&
      element.checkVisibility({ visibilityProperty: true })
    );
  }

  function isOver(element) {
    const box = element.getBoundingClientRect();
    const { x, y } = pointer;
    return x >= box.left && x <= box.right && y >= box.top && y <= box.bottom;
  }

  /** The video that should have the button now, if any. */
  function choose() {
    if (document.fullscreenElement) {
      return undefined;
    }
    const all = [...document.getElementsByTagName("video")].filter(fits);
    const area = (element) => element.clientWidth * element.clientHeight;
    const largest = (some) => some.sort((a, b) => area(b) - area(a))[0];
    const moved = Date.now() - pointer.at < RESTING;
    return (
      largest(all.filter((one) => isOver(one) && (moved || one.paused))) ??
      largest(all.filter((one) => one.paused))
    );
  }

  function update() {
    planned = false;
    if (menu && video?.isConnected && !document.fullscreenElement) {
      place();
      return;
    }
    if (menu) {
      close();
    }
    video = choose();
    if (!video) {
      host?.remove();
      return;
    }
    if (!host) {
      build();
    }
    if (!host.isConnected) {
      document.documentElement.append(host);
    }
    place();
    clearTimeout(hiding);
    if (!video.paused) {
      hiding = setTimeout(update, RESTING);
    }
  }

  function plan() {
    if (!planned) {
      planned = true;
      requestAnimationFrame(update);
    }
  }

  function place() {
    const box = video.getBoundingClientRect();
    const top = Math.max(box.top, 0) + EDGE;
    root.style.top = `${top}px`;
    root.style.right = `${Math.max(document.documentElement.clientWidth - box.right, 0) + EDGE}px`;
    if (menu) {
      const room = innerHeight - top - BUTTON - 2 * EDGE;
      menu.style.maxHeight = `${Math.max(room, 80)}px`;
    }
  }

  function close() {
    clearTimeout(pointing);
    clearTimeout(leaving);
    round += 1;
    if (menu) {
      menu.remove();
      menu = undefined;
      plan();
    }
  }

  /** Where this video is. The background script adds the page around a frame. */
  function where() {
    const file = video.currentSrc || video.src;
    return {
      url: location.href,
      media_url: /^https?:/i.test(file) ? file : undefined,
    };
  }

  function show() {
    clearTimeout(pointing);
    if (menu || !video) {
      return;
    }
    menu = make("div", "menu");
    menu.setAttribute("role", "menu");
    root.append(menu);
    place();
    list(where());
  }

  function fill(...elements) {
    menu.replaceChildren(...elements);
  }

  function note(message, bad = false) {
    const line = make("div", bad ? "note bad" : "note", message);
    line.setAttribute("role", "status");
    return line;
  }

  /** Asks Oxihaul. Resolves to nothing if the menu was closed meanwhile. */
  async function ask(request) {
    const before = round;
    let answer;
    try {
      answer = await browser.runtime.sendMessage({ video: request });
    } catch {
      // The extension was updated or removed under this page.
      answer = undefined;
    }
    if (before !== round || !menu) {
      return undefined;
    }
    if (!answer || answer.type === "failed" || answer.type === "quitting") {
      fill(note(answer?.message || text("noAnswer"), true));
      return undefined;
    }
    return answer;
  }

  async function list(page) {
    fill(note(text("looking")));
    const answer = await ask({ type: "list_formats", ...page });
    if (answer?.type === "needs_helpers") {
      const get = make("button", "main", text("getThem", String(answer.megabytes)));
      onReal(get, "click", () => fetch(page, false));
      fill(note(text("needed")), get);
    } else if (answer?.type === "getting") {
      await follow(page, answer);
    } else if (answer?.type === "formats") {
      showFormats(page, answer);
    }
  }

  /** Gets the programs that do the work, then shows the formats. */
  async function fetch(page, engine) {
    await follow(page, await ask({ type: "get_helpers", start: true, engine }));
  }

  /** Shows how far the programs are, until they are there. */
  async function follow(page, first) {
    let answer = first;
    while (answer?.type === "getting") {
      fill(note(text("getting", String(answer.percent))));
      const before = round;
      await new Promise((resolve) => setTimeout(resolve, ASKING));
      if (before !== round) {
        return;
      }
      answer = await ask({ type: "get_helpers", start: false, engine: false });
    }
    if (answer) {
      await list(page);
    }
  }

  function showFormats(page, { formats, needs_engine: needsEngine }) {
    const lines = [];
    const add = (title, kinds) => {
      const some = formats.filter((format) => kinds.includes(format.kind));
      if (some.length > 0) {
        lines.push(make("div", "group", title));
      }
      for (const format of some) {
        const line = make("button", "item");
        line.type = "button";
        line.setAttribute("role", "menuitem");
        line.append(make("span", "", name(format)), make("span", "", size(format)));
        onReal(line, "click", () => start(page, format.id));
        lines.push(line);
      }
    };
    add(text("video"), ["video"]);
    add(text("audioOnly"), ["audio", "mp3"]);
    if (needsEngine) {
      const get = make("button", "item");
      get.type = "button";
      get.append(make("span", "", text("getEngine")));
      onReal(get, "click", () => fetch(page, true));
      lines.push(make("div", "group", text("needsEngine")), get);
    }
    fill(...lines);
  }

  function name({ kind, height, frames, extension, bitrate }) {
    const type = extension.toUpperCase();
    if (kind === "mp3") {
      return text("converted", type);
    }
    if (kind === "audio") {
      return bitrate ? `${type} · ${bitrate} kbit/s` : type;
    }
    return height ? `${height}p${frames ?? ""} · ${type}` : type;
  }

  /** Like in Oxihaul itself: 1 KB is 1024 bytes. */
  function size({ size, about }) {
    if (!size) {
      return "";
    }
    const units = text("units").split(" ");
    let value = size / 1024;
    let unit = 0;
    while (value >= 999.5 && unit < units.length - 1) {
      value /= 1024;
      unit += 1;
    }
    const number = value.toLocaleString(browser.i18n.getUILanguage(), {
      maximumFractionDigits: value < 99.95 ? 1 : 0,
    });
    return `${about ? "≈ " : ""}${number} ${units[unit]}`;
  }

  async function start(page, choice) {
    fill(note(text("starting")));
    const answer = await ask({ type: "start_media", page, choice });
    if (answer) {
      fill(note(text("started")));
      clearTimeout(leaving);
      leaving = setTimeout(close, 4 * LEAVING);
    }
  }

  addEventListener(
    "pointermove",
    (event) => {
      if (event.isTrusted) {
        pointer = { x: event.clientX, y: event.clientY, at: Date.now() };
        plan();
      }
    },
    { capture: true, passive: true },
  );
  for (const type of ["loadstart", "loadedmetadata", "play", "pause", "ended", "emptied", "encrypted"]) {
    // These don't bubble, but they can be caught on the way down.
    document.addEventListener(type, plan, true);
  }
  document.addEventListener("fullscreenchange", plan, true);
  addEventListener("scroll", plan, { capture: true, passive: true });
  addEventListener("resize", plan, { passive: true });
  addEventListener("load", plan);
  plan();
})();
