// Offers downloads to Oxihaul. Firefox's own download stops only after Oxihaul
// has confirmed that it has the file. Any other outcome leaves it to Firefox.
"use strict";

const BRIDGE = "oxihaul";
const VERSION = 1;

/** Longest wait for Oxihaul, which may have to start first. */
const PATIENCE = 12_000;
/** The same for the formats of a video, which come from a slow site. */
const LONG_PATIENCE = 130_000;
/** How long a click counts, for what the page said about it. */
const RECENT = 5_000;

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

browser.runtime.onMessage.addListener((message, sender) => {
  if (message.video) {
    return askAboutVideo(message.video, sender);
  }
  const until = Date.now() + RECENT;
  if (message.skip) {
    skipUntil = until;
  } else if (message.name) {
    named = { ...message, from: sender.url, until };
  }
  return undefined;
});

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
  const answer = await talk(download, PATIENCE);
  if (answer.type !== "done") {
    throw new Error(answer.message ?? "Oxihaul is closing");
  }
}

/** Passes a request from the menu of a video on, and gives back the answer. */
async function askAboutVideo(message, sender) {
  const page = ({ url, media_url }) => ({
    url,
    media_url,
    // Some players only work inside the page that they belong to.
    referer: sender.frameId === 0 ? undefined : sender.tab?.url,
  });
  let request;
  switch (message.type) {
    case "list_formats":
      request = { type: "list_formats", ...page(message) };
      break;
    case "start_media":
      request = { type: "start_media", page: page(message.page), choice: message.choice };
      break;
    case "get_helpers":
      request = { type: "get_helpers", start: message.start, engine: message.engine };
      break;
    default:
      return undefined;
  }
  try {
    return await talk(request, LONG_PATIENCE);
  } catch (error) {
    console.info(`No answer about a video: ${error.message}`);
    return undefined;
  }
}

/** Asks Oxihaul one thing. Fails if it doesn't answer in time. */
async function talk(request, patience) {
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
    const hello = await ask({ type: "hello" });
    if (hello.type !== "hello" || hello.version !== VERSION) {
      throw new Error(hello.message ?? "this version of Oxihaul doesn't fit");
    }
    return await ask(request);
  } finally {
    clearTimeout(timer);
    // Tells Oxihaul to forget a download, if it is still working on it.
    port.disconnect();
  }
}
