// Shows what can be downloaded from a page with a video. The button on videos and
// the toolbar button share this.
"use strict";

/** The colours of Oxihaul, and how its lists look. */
const OXIHAUL_STYLE = `
    * { box-sizing: border-box; }
    .look {
      --window: #f6f2ee; --popup: #fff; --border: #3c230f1f; --text: #1f1712;
      --muted: #66554a; --hover: #3c230f12; --accent: #a34e0a;
      --on-accent: #fff; --bad: #9c2417; --switch: #b9aca1;
      color: var(--text);
      font: 500 12px/16px Inter, "Segoe UI", system-ui, sans-serif;
    }
    @media (prefers-color-scheme: dark) {
      .look {
        --window: #1d1713; --popup: #2a221c; --border: #fff5eb1f;
        --text: #f5ede6; --muted: #b8aa9c; --hover: #fff5eb17;
        --accent: #f28c28; --on-accent: #1c1410; --bad: #ff9485; --switch: #6a5c51;
      }
    }
    button { font: inherit; color: inherit; border: 0; margin: 0; cursor: pointer; }
    button:focus-visible { outline: 2px solid var(--accent); outline-offset: -2px; }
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

/**
 * Fills `list` with the formats of a page, and downloads the chosen one.
 *
 * `listen` is how a button hears about its clicks, and `started` is called when
 * Oxihaul has the download.
 */
function oxihaulFormats(list, listen, started) {
  /** How often to ask how far the programs are. */
  const ASKING = 700;

  /** Late answers are left out. */
  let stopped = false;

  const text = (name, ...values) => browser.i18n.getMessage(name, values);

  function make(tag, className, content) {
    const element = document.createElement(tag);
    element.className = className;
    if (content) {
      element.textContent = content;
    }
    return element;
  }

  function fill(...elements) {
    list.replaceChildren(...elements);
  }

  function note(message, bad = false) {
    const line = make("div", bad ? "note bad" : "note", message);
    line.setAttribute("role", "status");
    return line;
  }

  /** Asks Oxihaul. Resolves to nothing if nobody waits for it any more. */
  async function ask(request) {
    let answer;
    try {
      answer = await browser.runtime.sendMessage({ video: request });
    } catch {
      // The extension was updated or removed under this page.
      answer = undefined;
    }
    if (stopped) {
      return undefined;
    }
    if (!answer || answer.type === "failed" || answer.type === "quitting") {
      fill(note(answer?.message || text("noAnswer"), true));
      return undefined;
    }
    return answer;
  }

  async function show(page) {
    fill(note(text("looking")));
    const answer = await ask({ type: "list_formats", ...page });
    if (answer?.type === "needs_helpers") {
      const get = make("button", "main", text("getThem", String(answer.megabytes)));
      listen(get, "click", () => fetch(page, false));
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
      await new Promise((resolve) => setTimeout(resolve, ASKING));
      if (stopped) {
        return;
      }
      answer = await ask({ type: "get_helpers", start: false, engine: false });
    }
    if (answer) {
      await show(page);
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
        listen(line, "click", () => start(page, format.id));
        lines.push(line);
      }
    };
    add(text("video"), ["video"]);
    add(text("audioOnly"), ["audio", "mp3"]);
    if (needsEngine) {
      const get = make("button", "item");
      get.type = "button";
      get.append(make("span", "", text("getEngine")));
      listen(get, "click", () => fetch(page, true));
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
      started();
    }
  }

  return {
    show,
    stop() {
      stopped = true;
    },
  };
}
