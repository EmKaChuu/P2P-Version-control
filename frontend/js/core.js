// Shared helpers: IPC, DOM builder (no innerHTML: all text goes through textContent), toasts, tiny router.
"use strict";

const tauri = window.__TAURI__;

// Native append() would print "null"/"false" for skipped children (conditional UI pieces): drop them instead.
(function () {
  for (const name of ["append", "replaceChildren"]) {
    const native = Element.prototype[name];
    Element.prototype[name] = function (...kids) {
      return native.apply(this, kids.flat(Infinity).filter((k) => k != null && k !== false));
    };
  }
})();

/** Calls a Rust channel. Outside Tauri (a plain browser) it rejects, so the page still loads for design work. */
async function rpc(channel, ...args) {
  if (!tauri) throw new Error("Brak środowiska Tauri.");
  return tauri.core.invoke("ipc", { channel, args });
}

function onEvent(name, cb) {
  if (tauri && tauri.event) tauri.event.listen(name, (e) => cb(e.payload));
}

/** h("div", {class: "x", onclick: fn, "data-a": 1}, child, "text", ...) */
function h(tag, props, ...kids) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(props || {})) {
    if (v === false || v == null) continue;
    if (k === "class") el.className = v;
    else if (k.startsWith("on") && typeof v === "function") el.addEventListener(k.slice(2), v);
    else if (k === "value") el.value = v;
    else if (k === "checked") el.checked = !!v;
    else if (k === "disabled") el.disabled = !!v;
    else el.setAttribute(k, v === true ? "" : String(v));
  }
  for (const kid of kids.flat(Infinity)) {
    if (kid == null || kid === false) continue;
    el.append(kid instanceof Node ? kid : document.createTextNode(String(kid)));
  }
  return el;
}

function toast(text, kind) {
  const el = h("div", { class: "toast " + (kind || "") }, text);
  document.getElementById("toasts").append(el);
  setTimeout(() => el.remove(), kind === "error" ? 8000 : 3500);
}

/** Runs an async action, shows its error as a toast, and keeps the button disabled while it works. */
async function run(button, action) {
  if (button) button.disabled = true;
  try {
    return await action();
  } catch (e) {
    toast(String(e && e.message ? e.message : e), "error");
    return undefined;
  } finally {
    if (button) button.disabled = false;
  }
}

async function copyText(text) {
  try {
    await navigator.clipboard.writeText(text);
    toast(t("common.copied"), "ok");
  } catch (_) {
    toast(text);
  }
}

function fmtTime(secs) {
  const d = new Date(secs * 1000);
  const p = (n) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
}

function fmtBytes(n) {
  if (n < 1024) return n + " B";
  const u = ["KiB", "MiB", "GiB", "TiB"];
  let i = -1;
  do { n /= 1024; i++; } while (n >= 1024 && i < u.length - 1);
  return n.toFixed(1) + " " + u[i];
}

/** A text field plus the native folder picker. */
function folderInput(value, placeholder, onChange) {
  const input = h("input", { type: "text", value: value || "", placeholder: placeholder || "", "aria-label": t("common.folder") });
  if (onChange) input.addEventListener("input", () => onChange(input.value));
  const pick = h("button", { class: "btn", type: "button", onclick: async () => {
    const dir = await run(null, () => rpc("dialog:pick-folder"));
    if (dir) { input.value = dir; if (onChange) onChange(dir); }
  } }, t("common.pick"));
  return { input, row: h("div", { class: "row grow" }, input, pick) };
}

// ---- router: views are functions (container, params) -> void
const App = { view: null, params: null, settings: null, serve: { running: false }, info: null };

function go(view, params) {
  App.view = view;
  App.params = params || {};
  renderNav();
  const main = document.getElementById("main");
  main.replaceChildren();
  const fn = App.views[view];
  Promise.resolve(fn(main, App.params)).catch((e) => toast(String(e && e.message ? e.message : e), "error"));
}

App.views = {};

function renderNav() {
  const items = [["repos", "nav.repos"], ["join", "nav.join"], ["friends", "nav.friends"], ["settings", "nav.settings"]];
  const active = App.view === "repo" ? "repos" : App.view;
  const net = App.serve.error ? "err" : App.serve.running ? "on" : "";
  const nav = document.getElementById("nav");
  nav.replaceChildren(
    h("div", { class: "brand" }, t("app.name")),
    ...items.map(([id, key]) => h("button", { class: "item" + (active === id ? " active" : ""), "data-nav": id, onclick: () => go(id) }, t(key))),
    h("div", { class: "spacer" }),
    h("div", { class: "net", id: "net-state", title: App.serve.error || "" }, h("span", { class: "dot " + net }), t(App.serve.error ? "net.error" : App.serve.running ? "net.on" : "net.off")),
  );
}
