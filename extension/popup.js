// The window under the toolbar button: what Oxihaul catches, and what it can do
// with the page.
"use strict";

(async () => {
  const text = (name) => browser.i18n.getMessage(name);
  const element = (id) => document.getElementById(id);

  const style = document.createElement("style");
  style.textContent = OXIHAUL_STYLE;
  // The page's own style comes after it, and so wins.
  document.head.prepend(style);
  document.documentElement.lang = browser.i18n.getUILanguage();
  for (const one of document.querySelectorAll("[data-text]")) {
    one.textContent = text(one.dataset.text);
  }

  /** Whether Oxihaul catches downloads at all. */
  let catching = true;
  /** The same for the site of the page. Unknown until Oxihaul has said it. */
  let here;

  function show() {
    element("catch").setAttribute("aria-checked", String(catching));
    document.body.classList.toggle("off", !catching);
    element("icon").src = catching ? "icon.svg" : "icon-off.svg";
    const site = element("site");
    if (here === undefined) {
      site.removeAttribute("role");
      site.removeAttribute("aria-checked");
    } else {
      site.setAttribute("role", "switch");
      site.setAttribute("aria-checked", String(here));
    }
    const off = here === false ? "offHere" : "on";
    element("state").textContent = text(catching ? off : "off");
  }

  const [tab] = await browser.tabs.query({ active: true, currentWindow: true });
  const isPage = /^https?:/i.test(tab?.url ?? "");
  for (const id of ["site", "video", "scan"]) {
    element(id).hidden = !isPage;
  }
  ({ catching } = await browser.storage.local.get({ catching }));
  show();

  element("catch").addEventListener("click", async () => {
    catching = !catching;
    show();
    await browser.storage.local.set({ catching });
  });

  /** Only the last question counts, however long the others take. */
  let asked = 0;
  let waiting = false;

  /** Asks Oxihaul about the site, or changes what it does with it. */
  async function ask(request) {
    asked += 1;
    const now = asked;
    waiting = true;
    const answer = await browser.runtime.sendMessage({
      popup: { type: "site", url: new URL(tab.url).origin, ...request },
    });
    if (now !== asked) {
      return;
    }
    waiting = false;
    here = answer?.type === "site" ? !answer.left : undefined;
    let where = answer?.site;
    if (answer?.type === "asleep") {
      where = text("asleep");
    }
    element("where").textContent = where ?? (answer?.message || text("noAnswer"));
    show();
  }

  element("site").addEventListener("click", () => {
    if (here === undefined) {
      if (waiting) {
        return;
      }
      // Asking again starts it, if it isn't running.
      element("where").textContent = text("starting");
      ask({ start: true });
      return;
    }
    here = !here;
    show();
    ask({ start: true, left: !here });
  });

  element("video").addEventListener("click", () => {
    element("actions").hidden = true;
    element("formats").hidden = false;
    const listen = (button, type, act) => button.addEventListener(type, act);
    oxihaulFormats(element("formats"), listen, () => {}).show({ url: tab.url, tab: tab.id });
  });

  /** Leaves something to the background script, which goes on without this. */
  async function leave(popup) {
    // It is in the way of what comes next.
    await Promise.race([
      browser.runtime.sendMessage({ popup }),
      new Promise((resolve) => setTimeout(resolve, 100)),
    ]);
    window.close();
  }
  element("scan").addEventListener("click", () => leave({ type: "scan", tab: tab.id }));
  element("open").addEventListener("click", () => leave({ type: "open" }));

  if (isPage) {
    element("where").textContent = new URL(tab.url).hostname;
    await ask({ start: false });
  }
})();
