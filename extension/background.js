// Offers downloads to Oxihaul. Firefox's own download stops only after Oxihaul
// has confirmed that it has the file. Any other outcome leaves it to Firefox.
"use strict";

const BRIDGE = "oxihaul";
const VERSION = 2;

/** Longest wait for Oxihaul, which may have to start first. */
const PATIENCE = 12_000;
/** The same for the formats of a video, which come from a slow site. */
const LONG_PATIENCE = 130_000;
/** How long a click counts, for what the page said about it. */
const RECENT = 5_000;

/** The same for handing over the links of a page, which can be many. */
const SCAN_PATIENCE = 60_000;
/** Longest part of a list of links, in bytes. Oxihaul takes twice as much. */
const LONGEST_PART = 500_000;

const PAGES = {
  urls: ["http://*/*", "https://*/*"],
  types: ["main_frame", "sub_frame"],
};

/** What Firefox shows, or handles in its own way, instead of downloading it. */
const SHOWN = new Set([
  "application/ecmascript",
  "application/http-index-format",
  "application/javascript",
  "application/json",
  "application/ogg",
  "application/pdf",
  "application/x-javascript",
  "application/x-x509-ca-cert",
  "application/x-x509-email-cert",
  "application/x-x509-server-cert",
  "application/x-x509-user-cert",
  "application/xhtml+xml",
  "application/xml",
]);
/** Add-ons, which Firefox installs itself. */
const ADD_ON = "application/x-xpinstall";

/** The headers Firefox sent, for each request without an answer. */
const sent = new Map();
/** Tabs that another page opened, and that have shown nothing yet. */
const blank = new Set();
let skipUntil = 0;
/** The name that a page gave to the link clicked last. */
let named = { until: 0 };

/** Whether to catch downloads, as chosen in the window of the toolbar button. */
let catching = browser.storage.local.get({ catching: true }).then(
  (saved) => saved.catching,
  () => true,
);
showCatching();
browser.storage.onChanged.addListener((changes) => {
  if (changes.catching) {
    catching = Promise.resolve(changes.catching.newValue ?? true);
    showCatching();
  }
});

/** Makes the toolbar button grey while nothing is caught. */
async function showCatching() {
  const on = await catching;
  browser.browserAction.setIcon({ path: on ? "icon.svg" : "icon-off.svg" });
  browser.browserAction.setTitle({
    title: on ? "Oxihaul" : `Oxihaul: ${browser.i18n.getMessage("off")}`,
  });
}

browser.runtime.onMessage.addListener((message, sender) => {
  if (message.popup) {
    // Pages have no say in this.
    const own = sender.url === browser.runtime.getURL("popup.html");
    return own ? answerPopup(message.popup) : undefined;
  }
  if (message.video) {
    return askAboutVideo(message.video, sender);
  }
  if (message.inFrame) {
    return tellAround(message.inFrame, sender);
  }
  if (message.isProtected) {
    oxihaulStreams.protect(sender.tab.id, sender.frameId);
    return undefined;
  }
  const until = Date.now() + RECENT;
  if (message.skip) {
    skipUntil = until;
  } else if (message.name) {
    named = { ...message, from: sender.url, until };
  }
  return undefined;
});

// Firefox puts these into a menu with the name of the extension.
for (const [id, contexts] of [
  ["downloadLink", ["link"]],
  ["downloadImage", ["image"]],
  ["downloadVideo", ["video"]],
  ["downloadSound", ["audio"]],
  ["scanPage", ["page", "frame", "image", "video", "audio"]],
  ["scanLink", ["link"]],
  ["scanSelection", ["selection"]],
]) {
  browser.menus.create({
    id,
    title: browser.i18n.getMessage(id),
    contexts,
    documentUrlPatterns: PAGES.urls,
    ...((id === "scanLink" || id.startsWith("download")) && {
      targetUrlPatterns: PAGES.urls,
    }),
  });
}

browser.menus.onClicked.addListener((info, tab) => {
  if (info.menuItemId.startsWith("download")) {
    attempt(download(info, tab));
  } else if (info.menuItemId === "scanLink") {
    attempt(scanLink(info, tab));
  } else {
    attempt(scanPage(info, tab));
  }
});

/** Waits for something that someone chose, and says so if it doesn't work. */
async function attempt(work) {
  try {
    await work;
  } catch (error) {
    console.info(`Oxihaul couldn't do it: ${error.message}`);
    // Someone is waiting for something that won't come.
    browser.notifications.create({
      type: "basic",
      title: "Oxihaul",
      message: error.reason || browser.i18n.getMessage(error.text ?? "noAnswer"),
    });
  }
}

/** An answer for someone who can see it. */
function failed(error) {
  return { type: "failed", message: browser.i18n.getMessage(error.text ?? "noAnswer") };
}

/** Does what someone chose in the window of the toolbar button. */
async function answerPopup(message) {
  switch (message.type) {
    case "site": {
      const { url, left, start } = message;
      try {
        return await talk([{ type: "site", url, left }], PATIENCE, start ? "hello" : "knock");
      } catch (error) {
        console.info(`No answer about a site: ${error.message}`);
        return failed(error);
      }
    }
    case "scan": {
      const tab = await browser.tabs.get(message.tab);
      return attempt(scanPage({ menuItemId: "scanPage" }, tab));
    }
    case "open":
      return attempt(deliver([{ type: "show" }]));
    default:
      return undefined;
  }
}

browser.tabs.onCreated.addListener((tab) => {
  if (tab.openerTabId !== undefined) {
    blank.add(tab.id);
  }
});
browser.tabs.onRemoved.addListener((id) => blank.delete(id));

browser.webRequest.onSendHeaders.addListener(
  (request) => sent.set(request.requestId, request.requestHeaders),
  PAGES,
  ["requestHeaders"],
);
browser.webRequest.onErrorOccurred.addListener(
  (request) => sent.delete(request.requestId),
  PAGES,
);
browser.webRequest.onCompleted.addListener((request) => {
  sent.delete(request.requestId);
  if (request.type === "main_frame") {
    blank.delete(request.tabId);
  }
}, PAGES);

browser.webRequest.onHeadersReceived.addListener(
  (response) => {
    if (!isDownload(response)) {
      return {};
    }
    if (Date.now() < skipUntil) {
      skipUntil = 0;
      return {};
    }
    return handOver(response);
  },
  PAGES,
  ["blocking", "responseHeaders"],
);

function header(headers, name) {
  return headers?.find((one) => one.name.toLowerCase() === name)?.value;
}

/** Whether Firefox is about to download this instead of showing it. */
function isDownload({ method, statusCode, responseHeaders }) {
  // What a form sent can't be asked for again.
  if (method !== "GET" || statusCode !== 200) {
    return false;
  }
  const type = (header(responseHeaders, "content-type") ?? "")
    .split(";")[0]
    .trim()
    .toLowerCase();
  if (type === ADD_ON) {
    return false;
  }
  const disposition = header(responseHeaders, "content-disposition") ?? "";
  if (/^\s*attachment\b/i.test(disposition)) {
    return true;
  }
  // When in doubt, it stays with Firefox.
  const [group, kind] = type.split("/");
  switch (group) {
    case "application":
      return Boolean(kind) && !SHOWN.has(type) && !/\+(xml|json)$/.test(kind);
    case "audio":
    case "video":
      return document.createElement("video").canPlayType(type) === "";
    case "font":
      return true;
    default:
      return false;
  }
}

async function handOver(response) {
  if (!(await catching)) {
    return {};
  }
  const headers = sent.get(response.requestId);
  const download = {
    type: "add_download",
    url: response.url,
    // Exactly what Firefox told this server, so nothing more gets out.
    page_url: header(headers, "referer"),
    cookies: header(headers, "cookie"),
    user_agent: header(headers, "user-agent"),
    file_name: suggestedName(response),
    disposition: header(response.responseHeaders, "content-disposition"),
    size: size(response.responseHeaders),
    // Only for the rules in Oxihaul: the site in the tab, also for a file from
    // another one.
    shown_url: origin(response.frameAncestors?.at(-1)?.url ?? response.originUrl),
  };
  try {
    await offer(download);
  } catch (error) {
    // The reason never contains the link.
    console.info(`Left to Firefox: ${error.message}`);
    return {};
  }
  if (response.type === "main_frame" && blank.delete(response.tabId)) {
    // It was opened only for this download, and would stay empty.
    browser.tabs.remove(response.tabId).catch(() => {});
  }
  return { cancel: true };
}

function origin(url) {
  return url && new URL(url).origin;
}

/** The name from the page, when Firefox would use it too. */
function suggestedName({ url, responseHeaders }) {
  const disposition = header(responseHeaders, "content-disposition") ?? "";
  if (Date.now() >= named.until || /filename/i.test(disposition)) {
    return undefined;
  }
  const link = new URL(named.url);
  link.hash = "";
  // Pages can't rename the files of other sites.
  const own = link.origin === new URL(named.from).origin;
  return own && link.href === url ? named.name : undefined;
}

/** The length of the file, if the server said so. */
function size(headers) {
  // Otherwise it's the length after compression.
  if ((header(headers, "content-encoding") ?? "identity") !== "identity") {
    return undefined;
  }
  const length = Number.parseInt(header(headers, "content-length"), 10);
  return Number.isSafeInteger(length) && length >= 0 ? length : undefined;
}

/** Resolves once Oxihaul has the download, and fails in every other case. */
async function offer(download) {
  const answer = await talk([download], PATIENCE);
  if (answer.type !== "done") {
    throw new Error(answer.message ?? "Oxihaul is closing");
  }
}

/**
 * Tells the page around a frame about the video in it, because a button outside
 * the video has no room in the frame. Resolves to whether that page shows it.
 */
async function tellAround(video, sender) {
  try {
    // Only the script that finds this frame in its own page answers.
    const message = { inFrame: { ...video, frame: sender.frameId } };
    return (await browser.tabs.sendMessage(sender.tab.id, message)) === true;
  } catch {
    return false;
  }
}

/** Passes a request from the menu of a video on, and gives back the answer. */
async function askAboutVideo(message, sender) {
  // The window of the toolbar button asks about another tab.
  const isOwn = sender.url === browser.runtime.getURL("popup.html");
  const page = async ({ url, media_url, frame, tab: wanted, since }) => {
    const tab = isOwn ? await browser.tabs.get(wanted) : sender.tab;
    // A page shows the button for the videos in its frames too.
    const from = isOwn ? undefined : (frame ?? sender.frameId);
    const again = message.type === "start_media";
    return {
      url,
      media_url,
      // Some players only work inside the page that they belong to.
      referer: isOwn || from === 0 ? undefined : tab.url,
      // A file with a link of its own needs nothing else.
      streams: media_url ? [] : oxihaulStreams.of(tab.id, from, since, again),
      title: tab.title?.slice(0, 300),
    };
  };
  let request;
  switch (message.type) {
    case "list_formats":
      request = { type: "list_formats", ...(await page(message)) };
      break;
    case "start_media":
      request = { type: "start_media", page: await page(message.page), choice: message.choice };
      break;
    case "set_up_video":
      request = { type: "set_up_video" };
      break;
    default:
      return undefined;
  }
  try {
    return await talk([request], LONG_PATIENCE);
  } catch (error) {
    console.info(`No answer about a video: ${error.message}`);
    return failed(error);
  }
}

/** Downloads the link, picture, video or sound that someone chose. */
async function download(info, tab) {
  const url = info.menuItemId === "downloadLink" ? info.linkUrl : info.srcUrl;
  await deliver([
    {
      type: "add_download",
      ...(await visitor(url, tab)),
      page_url: referrer(info.frameUrl ?? info.pageUrl, url),
      // The rules are for downloads that nobody chose this way.
      chosen: true,
    },
  ]);
}

/** What Firefox usually tells a server about the page that its link is on. */
function referrer(page, url) {
  const from = new URL(page);
  const to = new URL(url);
  const isSafe = from.protocol === "http:" || to.protocol === "https:";
  if (!/^https?:$/.test(from.protocol) || !isSafe) {
    return undefined;
  }
  if (from.origin !== to.origin) {
    return `${from.origin}/`;
  }
  from.username = "";
  from.password = "";
  from.hash = "";
  return from.href;
}

/** Sends every link on a page to Oxihaul, which opens a window with the files. */
async function scanPage(info, tab) {
  const selected = info.menuItemId === "scanSelection";
  const where = {
    ...(selected ? { frameId: info.frameId } : { allFrames: true }),
    matchAboutBlank: true,
  };
  let frames;
  try {
    await browser.tabs.executeScript(tab.id, { ...where, file: "scan.js" });
    frames = await browser.tabs.executeScript(tab.id, {
      ...where,
      code: `oxihaulScan(${selected})`,
    });
  } catch (error) {
    // Firefox protects some pages from every extension.
    error.text = "protectedPage";
    throw error;
  }
  const links = frames.flat().filter(Boolean);
  if (selected && info.selectionText) {
    // The page can't tell what is selected in a text field.
    links.push({ url: info.selectionText, place: "text" });
  }
  const scan = {
    type: "scan_page",
    id: crypto.randomUUID(),
    title: (tab.title ?? "").slice(0, 300),
    ...(await visitor(tab.url, tab)),
  };
  const parts = split(links);
  const requests = parts.map((part, at) => ({
    ...scan,
    links: part,
    last: at === parts.length - 1,
  }));
  await deliver(requests);
}

/** Lets Oxihaul look at the page or the file behind a link. */
async function scanLink(info, tab) {
  await deliver([
    { type: "scan_link", page_url: tab.url, ...(await visitor(info.linkUrl, tab)) },
  ]);
}

/** A link and what Firefox would tell its site. No other site gets the cookies. */
async function visitor(url, tab) {
  const cookies = await browser.cookies.getAll({
    url,
    storeId: tab.cookieStoreId,
    firstPartyDomain: null,
  });
  return {
    url,
    user_agent: navigator.userAgent,
    cookies: cookies.map(({ name, value }) => `${name}=${value}`).join("; ") || undefined,
  };
}

/** Cuts a list into parts that are short enough for one message. */
function split(links) {
  const encoder = new TextEncoder();
  const parts = [[]];
  let size = 0;
  for (const link of links) {
    const length = encoder.encode(JSON.stringify(link)).length + 1;
    if (size + length > LONGEST_PART) {
      parts.push([]);
      size = 0;
    }
    parts.at(-1).push(link);
    size += length;
  }
  return parts;
}

async function deliver(requests) {
  const answer = await talk(requests, SCAN_PATIENCE);
  if (answer.type !== "done") {
    const error = new Error(answer.message ?? "Oxihaul is closing");
    // Oxihaul says it in the user's language.
    error.reason = answer.message;
    throw error;
  }
}

/**
 * Asks Oxihaul several things, one after the other, and gives back the last answer.
 * Fails if it doesn't answer in time. With "knock" as the greeting, Oxihaul doesn't
 * start for this, and the answer can be "asleep".
 */
async function talk(requests, patience, greeting = "hello") {
  const port = browser.runtime.connectNative(BRIDGE);
  let timer;
  const stopped = new Promise((_, reject) => {
    port.onDisconnect.addListener(() =>
      reject(new Error(port.error?.message ?? "the bridge ended")),
    );
    timer = setTimeout(() => reject(new Error("no answer in time")), patience);
  });
  const ask = (message) => {
    const answer = new Promise((resolve) => {
      const listener = (reply) => {
        port.onMessage.removeListener(listener);
        resolve(reply);
      };
      port.onMessage.addListener(listener);
    });
    port.postMessage(message);
    return Promise.race([answer, stopped]);
  };
  try {
    const hello = await ask({ type: greeting });
    if (hello.type === "asleep") {
      return hello;
    }
    if (hello.type !== "hello" || hello.version !== VERSION) {
      const error = new Error(hello.message ?? "this version of Oxihaul doesn't fit");
      // The first version didn't know the other greeting.
      if (hello.type === "hello" || greeting === "knock") {
        error.text = "otherVersion";
      }
      throw error;
    }
    let answer;
    for (const request of requests) {
      answer = await ask(request);
      if (answer.type === "failed" || answer.type === "quitting") {
        break;
      }
    }
    return answer;
  } finally {
    clearTimeout(timer);
    // Tells Oxihaul to forget a download, if it is still working on it.
    port.disconnect();
  }
}
