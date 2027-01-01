// Shows a small button next to videos, and a menu with what can be downloaded.
//
// The button is outside the video, because many players have their own buttons in
// the corners. A video that fills its frame leaves no room for that, so then the
// page around the frame shows the button.
//
// The page can't see or change any of it: everything is in a closed shadow
// root, and only real clicks count.
"use strict";

(() => {
  /** Smaller ones are mostly previews and advertisements. */
  const SMALLEST = { width: 200, height: 120 };
  const BUTTON = 24;
  /** Between the video and the button. */
  const GAP = 2;
  const EDGE = 8;
  const MENU_WIDTH = 220;
  /** Passing over the button doesn't count as pointing at it. */
  const POINTING = 200;
  /** How long the menu stays when the pointer leaves it. */
  const LEAVING = 500;
  /** How long the button stays while nothing moves over a running video. */
  const RESTING = 2500;
  /** The button doesn't cover any of these. */
  const CONTROLS = `a, button, input, select, textarea, label, summary, [onclick],
    [contenteditable], [role=button], [role=link], [role=tab], [role=menuitem]`;
  const PLAYERS = "video, iframe, embed, object";
  /** How often to ask the page around a frame, which may still be loading. */
  const MOST_TRIES = 6;
  const TRYING = 500;

  const text = (name, ...values) => browser.i18n.getMessage(name, values);

  const STYLE = `
    :host { all: initial; }
    ${OXIHAUL_STYLE}
    .root {
      position: fixed; z-index: 2147483647;
      width: ${BUTTON}px; height: ${BUTTON}px;
      user-select: none; -moz-user-select: none;
    }
    .open {
      display: flex; align-items: center; justify-content: center;
      width: 100%; height: 100%; padding: 0;
      border-radius: 6px; background: var(--window);
      border: 1px solid var(--border); box-shadow: 0 1px 4px #0005;
    }
    .open svg { width: 14px; height: 14px; stroke: var(--accent); }
    .menu {
      position: absolute; width: ${MENU_WIDTH}px; padding: 4px; overflow-y: auto;
      border-radius: 8px; background: var(--popup);
      border: 1px solid var(--border); box-shadow: 0 4px 16px #0004;
    }
  `;

  let host;
  let root;
  let open;
  let menu;
  /**
   * What the button is for: a video, or a frame with one.
   * `{ element, paused, shown, page }`
   */
  let video;
  /** Where the button is, and for which place of the video that was found. */
  let spot;
  /** Videos in the frames of this page, by the number of the frame. */
  const inFrames = new Map();
  /** When each video began, for what was loaded for it. */
  const begun = new WeakMap();
  /** What the page around this one knows. */
  let told = "null";
  /** Whether that page shows the button. Not known before it answers. */
  let isAround;
  let tries = 0;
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

  function isLarge(element) {
    const box = element.getBoundingClientRect();
    return (
      box.width >= SMALLEST.width &&
      box.height >= SMALLEST.height &&
      box.bottom > BUTTON &&
      box.top < innerHeight - BUTTON &&
      box.right > BUTTON &&
      box.left < innerWidth - BUTTON &&
      element.checkVisibility({ visibilityProperty: true })
    );
  }

  function fits(element) {
    return (
      // Copy-protected.
      !element.mediaKeys &&
      Boolean(element.currentSrc || element.src || element.srcObject) &&
      isLarge(element)
    );
  }

  function isOver(element, around = 0) {
    const box = element.getBoundingClientRect();
    const { x, y } = pointer;
    return (
      x >= box.left - around &&
      x <= box.right + around &&
      y >= box.top - around &&
      y <= box.bottom + around
    );
  }

  /** Everything that the button could be for. */
  function all() {
    const own = [...document.getElementsByTagName("video")].filter(fits).map((element) => ({
      element,
      paused: element.paused,
      shown: false,
      page: () => {
        const file = element.currentSrc || element.src;
        return {
          url: location.href,
          media_url: /^https?:/i.test(file) ? file : undefined,
          since: begun.get(element),
        };
      },
    }));
    const others = [];
    for (const [frame, { element, shown, page }] of inFrames) {
      if (!element.isConnected) {
        inFrames.delete(frame);
      } else if (isLarge(element)) {
        others.push({ element, paused: false, shown, page: () => ({ ...page, frame }) });
      }
    }
    return [...own, ...others];
  }

  /** The one that should have the button now, if any. */
  function choose() {
    if (document.fullscreenElement) {
      return undefined;
    }
    const some = all();
    const area = ({ element }) => element.clientWidth * element.clientHeight;
    const largest = (few) => few.sort((a, b) => area(b) - area(a))[0];
    const moved = Date.now() - pointer.at < RESTING;
    return (
      largest(some.filter((one) => one.shown || (isOver(one.element) && (moved || one.paused)))) ??
      // On the way to the button, or on it.
      some.find(
        (one) => moved && one.element === video?.element && isOver(one.element, BUTTON + 2 * GAP),
      ) ??
      largest(some.filter((one) => one.paused))
    );
  }

  /** Whether the button would cover nothing that someone may want to click. */
  function isFree({ x, y }, avoided) {
    const [near, middle, far] = [3, BUTTON / 2, BUTTON - 3];
    const points = [
      [middle, middle],
      [near, near],
      [far, near],
      [near, far],
      [far, far],
    ];
    return points.every(([right, down]) => {
      const there = document.elementsFromPoint(x + right, y + down).find((one) => one !== host);
      return !there?.closest(avoided);
    });
  }

  /** The best place outside a video, if there is one. */
  function findOutside(box, wide, high) {
    const above = box.top - GAP - BUTTON;
    const right = box.right - BUTTON;
    const spots = [
      { x: right, y: above },
      { x: box.right + GAP, y: box.top },
      { x: right, y: box.bottom + GAP },
      { x: box.left, y: above },
      { x: box.left - GAP - BUTTON, y: box.top },
      { x: box.left, y: box.bottom + GAP },
    ].filter(({ x, y }) => x >= 0 && y >= 0 && x + BUTTON <= wide && y + BUTTON <= high);
    const free = spots.find((one) => isFree(one, `${CONTROLS}, ${PLAYERS}`));
    // What is around the video in a frame mostly belongs to the player.
    return free ?? (window === top ? spots[0] : undefined);
  }

  function findInside(box, wide) {
    const y = Math.max(box.top, 0) + EDGE;
    const left = Math.max(box.left, 0) + EDGE;
    const right = Math.min(box.right, wide) - EDGE - BUTTON;
    const spots = [right, left, (left + right) / 2].map((x) => ({ x, y }));
    return spots.find((one) => isFree(one, CONTROLS)) ?? spots[0];
  }

  /** Looks for a place again only when the video has moved, so the button stays. */
  function findSpot() {
    const box = video.element.getBoundingClientRect();
    const [wide, high] = [document.documentElement.clientWidth, innerHeight];
    const sides = [box.left, box.top, box.right, box.bottom, wide, high];
    const key = sides.map(Math.round).join();
    if (spot?.key !== key || spot.element !== video.element) {
      const outside = findOutside(box, wide, high);
      spot = { key, element: video.element, outside, inside: findInside(box, wide) };
    }
  }

  /** Tells the page around this one about the video here, or that there is none. */
  async function tellAround(news) {
    const text = JSON.stringify(news ?? null);
    if (window === top || text === told) {
      return;
    }
    told = text;
    if (!news) {
      isAround = undefined;
    }
    let answer = false;
    try {
      answer = await browser.runtime.sendMessage({ inFrame: news ?? { page: undefined } });
    } catch {
      // The extension was updated or removed under this page.
    }
    if (!news || text !== told) {
      return;
    }
    if (isAround !== answer) {
      isAround = answer;
      plan();
    }
    if (answer) {
      tries = 0;
    } else if (tries < MOST_TRIES) {
      tries += 1;
      setTimeout(() => {
        if (text === told) {
          told = "null";
          tellAround(news);
        }
      }, TRYING * tries);
    }
  }

  function update() {
    planned = false;
    if (menu && video?.element.isConnected && !document.fullscreenElement) {
      place();
      return;
    }
    if (menu) {
      close();
    }
    const before = video?.element;
    video = choose();
    clearTimeout(hiding);
    if (video && !video.paused) {
      hiding = setTimeout(update, RESTING);
    }
    if (!video) {
      host?.remove();
      const known = JSON.parse(told);
      tellAround(known && all().length > 0 ? { ...known, shown: false } : undefined);
      return;
    }
    if (video.element !== before) {
      spot = undefined;
    }
    findSpot();
    if (!spot.outside && window !== top) {
      tellAround({ page: video.page(), shown: true });
      if (isAround !== false) {
        host?.remove();
        return;
      }
    } else {
      tellAround(undefined);
    }
    if (!host) {
      build();
    }
    if (!host.isConnected) {
      document.documentElement.append(host);
    }
    place();
  }

  function plan() {
    if (!planned) {
      planned = true;
      requestAnimationFrame(update);
    }
  }

  function place() {
    findSpot();
    const { x, y } = spot.outside ?? spot.inside;
    root.style.left = `${x}px`;
    root.style.top = `${y}px`;
    if (menu) {
      const above = y - 2 * EDGE;
      const below = innerHeight - y - BUTTON - 2 * EDGE;
      const down = below >= above || below >= MENU_WIDTH;
      const away = `${BUTTON + 4}px`;
      menu.style.top = down ? away : "auto";
      menu.style.bottom = down ? "auto" : away;
      menu.style.maxHeight = `${Math.max(down ? below : above, 80)}px`;
      const toLeft = x + BUTTON >= MENU_WIDTH + EDGE;
      menu.style.right = toLeft ? "0" : "auto";
      menu.style.left = toLeft ? "auto" : "0";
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
    formats.show(video.page());
  }

  browser.runtime.onMessage.addListener(({ inFrame }) => {
    const element =
      inFrame &&
      [...document.querySelectorAll("iframe, frame")].find(
        (one) => browser.runtime.getFrameId(one) === inFrame.frame,
      );
    if (!element) {
      return undefined;
    }
    if (inFrame.page) {
      inFrames.set(inFrame.frame, { ...inFrame, element });
    } else {
      inFrames.delete(inFrame.frame);
    }
    plan();
    return Promise.resolve(true);
  });
  // The next page in this frame may have no video.
  addEventListener("pagehide", () => tellAround(undefined));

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
  document.addEventListener("loadstart", ({ target }) => begun.set(target, Date.now()), true);
  document.addEventListener(
    "encrypted",
    () => browser.runtime.sendMessage({ isProtected: true }).catch(() => {}),
    true,
  );
  document.addEventListener("fullscreenchange", plan, true);
  addEventListener("scroll", plan, { capture: true, passive: true });
  addEventListener("resize", plan, { passive: true });
  addEventListener("load", plan);
  plan();
})();
