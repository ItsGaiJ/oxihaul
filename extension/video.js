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

  const text = (name, ...values) => browser.i18n.getMessage(name, values);

  const STYLE = `
    :host { all: initial; }
    ${OXIHAUL_STYLE}
    .root {
      position: fixed; z-index: 2147483647;
      user-select: none; -moz-user-select: none;
    }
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
  /** Fills the menu while it is open. */
  let formats;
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
    root = make("div", "root look");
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
    formats?.stop();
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
    formats = oxihaulFormats(menu, onReal, () => {
      clearTimeout(leaving);
      leaving = setTimeout(close, 4 * LEAVING);
    });
    formats.show(where());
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
