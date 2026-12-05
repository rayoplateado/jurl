// The offline half of the impersonate rung: it runs a page's scripts in Lightpanda with every network request blocked,
// and reports the first navigation they ask for, the cookies they set, and nothing else.
//
// Adapted from sharp-search's challenge/challenge.mjs (MIT License, Copyright (c) 2026 Belluxx): the same idea of running
// an untrusted challenge offline and replaying its navigation, and the same form normalization. The runtime is jurl's
// Lightpanda rather than happy-dom in Deno. See THIRD_PARTY.md.
//
// Safety: this file is injected into a lightpanda fetch of an empty data: page. Lightpanda exposes no file, process or
// network API to the page's JavaScript; the fetch is started with --block-urls for http(s)/ws(s) and
// --block-private-networks, so even a script that escapes the interceptors below has nowhere to connect. The child process
// is killed at --terminate-ms, and jurl's watchdog kills it over its memory limit. The page's own external scripts are not
// loaded (their tags are removed), as sharp-search disables file loading.
//
// The page runs in a srcdoc iframe, so a navigation it starts cannot carry the harness away with it. A preload script runs
// before the page's own scripts: it fakes the original URL's location, cookie jar and user agent, intercepts navigations
// (location, form submit, anchor click, beacon, window.open) and answers fetch/XHR with an empty 204 so the page's code
// keeps running. The first navigation is posted to the parent, which puts it in data-jurl-done for jurl to read.

var JURL_PAGE = { url: __JURL_URL__, html: __JURL_HTML__ };

// Runs inside the child document, before any of the page's own scripts.
function jurlPreload() {
  var ORIGINAL = new URL(window.__JURL_PAGE_URL__);
  var cookies = {};
  var sent = false;

  function send(kind, data) {
    try {
      parent.postMessage({ __jurl: true, kind: kind, data: data }, "*");
    } catch (e) {}
  }

  function abs(u) {
    try {
      return new URL(u, ORIGINAL.href).href;
    } catch (e) {
      return String(u);
    }
  }

  function nav(url, method, body, type) {
    if (sent) return;
    sent = true;
    send("nav", {
      url: abs(url),
      method: (method || "GET").toUpperCase(),
      body: body || null,
      type: type || null
    });
  }

  function formNav(form) {
    var fields = [];
    try {
      var data = new FormData(form);
      data.forEach(function (value, name) {
        if (typeof value === "string") fields.push([name, value]);
      });
    } catch (e) {}
    var method = (form.getAttribute("method") || "GET").toUpperCase();
    var action = form.getAttribute("action") || ORIGINAL.href;
    function component(value) {
      // A form encodes a space as "+", as urlencoded forms do.
      return encodeURIComponent(value).replace(/%20/g, "+");
    }
    var encoded = fields
      .map(function (pair) {
        return component(pair[0]) + "=" + component(pair[1]);
      })
      .join("&");
    var url = abs(action);
    if (method === "GET") {
      if (encoded) url += (url.indexOf("?") >= 0 ? "&" : "?") + encoded;
      nav(url, "GET");
    } else {
      nav(url, method, encoded, "application/x-www-form-urlencoded");
    }
  }

  // The cookies the response set before this script ran are part of the jar the page sees.
  try {
    String(document.cookie || "")
      .split(";")
      .forEach(function (pair) {
        var i = pair.indexOf("=");
        if (i > 0) cookies[pair.slice(0, i).trim()] = pair.slice(i + 1).trim();
      });
  } catch (e) {}

  try {
    Object.defineProperty(Document.prototype, "cookie", {
      configurable: true,
      get: function () {
        return Object.keys(cookies)
          .map(function (name) {
            return name + "=" + cookies[name];
          })
          .join("; ");
      },
      set: function (value) {
        var pair = String(value).split(";")[0];
        var i = pair.indexOf("=");
        if (i > 0) {
          var name = pair.slice(0, i).trim();
          var cookie = pair.slice(i + 1).trim();
          cookies[name] = cookie;
          send("cookie", name + "=" + cookie);
        }
      }
    });
  } catch (e) {
    send("error", "cookie");
  }

  try {
    ["origin", "protocol", "host", "hostname", "port", "pathname", "search", "hash"].forEach(function (key) {
      Object.defineProperty(Location.prototype, key, {
        configurable: true,
        get: function () {
          if (key === "origin") return ORIGINAL.origin;
          if (key === "protocol") return ORIGINAL.protocol;
          if (key === "host") return ORIGINAL.host;
          if (key === "hostname") return ORIGINAL.hostname;
          if (key === "port") return ORIGINAL.port;
          if (key === "pathname") return ORIGINAL.pathname;
          if (key === "search") return ORIGINAL.search;
          return ORIGINAL.hash;
        }
      });
    });
    Object.defineProperty(Location.prototype, "href", {
      configurable: true,
      get: function () {
        return ORIGINAL.href;
      },
      set: function (value) {
        nav(value, "GET");
      }
    });
    Location.prototype.assign = function (value) {
      nav(value, "GET");
    };
    Location.prototype.replace = function (value) {
      nav(value, "GET");
    };
    Location.prototype.reload = function () {
      nav(ORIGINAL.href, "GET");
    };
  } catch (e) {
    send("error", "location");
  }

  try {
    Object.defineProperty(Navigator.prototype, "userAgent", {
      configurable: true,
      get: function () {
        return "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.6 Safari/605.1.15";
      }
    });
  } catch (e) {}

  // A challenge's own fetch/XHR is not a navigation: answer it empty and let the page go on to its form, cookie or
  // location. sharp-search ignores those requests from the page's own window too.
  try {
    window.fetch = function () {
      return Promise.resolve(new Response("", { status: 204, statusText: "No Content" }));
    };
    var realOpen = XMLHttpRequest.prototype.open;
    XMLHttpRequest.prototype.open = function (method, url) {
      this.__jurl = { method: method, url: url };
      return realOpen.apply(this, arguments);
    };
    XMLHttpRequest.prototype.send = function () {
      this.readyState = 4;
      this.status = 204;
      this.responseText = "";
      try {
        if (this.onreadystatechange) this.onreadystatechange();
      } catch (e) {}
      try {
        if (this.onload) this.onload();
      } catch (e) {}
    };
  } catch (e) {}

  try {
    HTMLFormElement.prototype.submit = function () {
      formNav(this);
    };
    HTMLFormElement.prototype.requestSubmit = function () {
      formNav(this);
    };
  } catch (e) {}

  try {
    HTMLAnchorElement.prototype.click = function () {
      if (this.href) nav(this.href, "GET");
    };
  } catch (e) {}

  try {
    navigator.sendBeacon = function (url) {
      nav(url, "POST");
      return true;
    };
  } catch (e) {}

  try {
    window.open = function (url) {
      nav(url, "GET");
      return null;
    };
  } catch (e) {}

  var idled = false;
  function idle() {
    if (idled) return;
    idled = true;
    send("idle", {});
  }
  if (document.readyState === "complete") setTimeout(idle, 0);
  else window.addEventListener("load", idle);
}

var outcome = { steps: [], cookies: [], errors: [] };
var finished = false;
var navigation = null;
var cookieTimer = null;
var idleTimer = null;

function finish() {
  if (finished) return;
  finished = true;
  try {
    document.documentElement.setAttribute("data-jurl-done", JSON.stringify(outcome));
  } catch (e) {}
}

window.addEventListener("message", function (event) {
  var message = event.data;
  if (!message || message.__jurl !== true) return;
  if (message.kind === "nav") {
    if (!navigation) {
      navigation = message.data;
      outcome.steps.push(navigation);
      setTimeout(finish, 250);
    }
  } else if (message.kind === "cookie") {
    outcome.cookies.push(message.data);
    if (!navigation) {
      if (cookieTimer) clearTimeout(cookieTimer);
      cookieTimer = setTimeout(finish, 1200);
    }
  } else if (message.kind === "idle") {
    if (!navigation) idleTimer = setTimeout(finish, 4500);
  } else if (message.kind === "error") {
    outcome.errors.push(message.data);
  }
});

setTimeout(function () {
  try {
    var html = JURL_PAGE.html
      .replace(/<script\b[^>]*\bsrc\s*=[^>]*>\s*<\/script>/gi, "")
      .replace(/<base\b[^>]*>/gi, "")
      .replace(/<meta\b[^>]*http-equiv\s*=\s*["']?refresh["']?[^>]*>/gi, "");
    var preload =
      "window.__JURL_PAGE_URL__=" + JSON.stringify(JURL_PAGE.url) + ";(" + jurlPreload.toString() + ")();";
    var tag = "<script>" + preload + "<\/script>";
    var base =
      '<base href="' + JURL_PAGE.url.replace(/&/g, "&amp;").replace(/"/g, "&quot;") + '">';
    if (/<head[^>]*>/i.test(html)) {
      html = html.replace(/<head[^>]*>/i, function (head) {
        return head + base + tag;
      });
    } else if (/<html[^>]*>/i.test(html)) {
      html = html.replace(/<html[^>]*>/i, function (root) {
        return root + "<head>" + base + tag + "</head>";
      });
    } else {
      html = "<head>" + base + tag + "</head>" + html;
    }
    var frame = document.createElement("iframe");
    // Opaque origin: the page's scripts can post a result to the harness, but cannot reach into it or replace the
    // harness's own document.
    frame.setAttribute("sandbox", "allow-scripts");
    frame.style.display = "none";
    frame.srcdoc = html;
    document.body.appendChild(frame);
  } catch (e) {
    outcome.errors.push("harness:" + e);
    finish();
  }
}, 0);

// Nothing was captured in time: report what there is (an empty result) so the runtime can stop.
setTimeout(finish, 6000);
