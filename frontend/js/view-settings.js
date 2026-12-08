"use strict";

// Screen 6: settings.
function applySettings(s) {
  App.settings = s;
  document.documentElement.dataset.theme = s.theme;
  setLang(s.lang);
}

App.views.settings = async function (root) {
  const s = { ...App.settings };
  const save = async () => {
    applySettings(await rpc("settings:set", s));
    toast(t("settings.saved"), "ok");
    go("settings");
  };
  const select = (id, options, value, onchange) => h("select", { id, onchange: (ev) => onchange(ev.target.value) }, options.map(([v, label]) => h("option", { value: v, selected: v === value }, label)));
  const explorer = await rpc("explorer:status").catch(() => false);
  const info = App.info || {};

  root.append(
    h("h1", null, t("settings.title")),
    h("div", { class: "panel col" },
      h("label", { class: "field" }, t("settings.theme"), select("set-theme", [["default", t("settings.theme.default")], ["funicular", t("settings.theme.funicular")], ["light", t("settings.theme.light")]], s.theme, (v) => { s.theme = v; save(); })),
      h("label", { class: "field" }, t("settings.lang"), select("set-lang", [["pl", "Polski"], ["en", "English"]], s.lang, (v) => { s.lang = v; save(); }))),
    h("div", { class: "panel col" },
      h("label", { class: "field" }, t("settings.home"), h("div", { class: "big-code", id: "home-path" }, info.home || "")),
      h("div", { class: "muted" }, t("settings.home-note"))),
    h("div", { class: "panel col" },
      h("h2", null, t("settings.history")),
      select("set-history", [["all", t("settings.history.all")], ["last", t("settings.history.last")]], s.history_mode, (v) => { s.history_mode = v; save(); }),
      h("label", { class: "field" }, t("settings.history.keep"), h("input", { type: "text", id: "set-keep", value: String(s.history_keep), onchange: (ev) => { s.history_keep = Number(ev.target.value) || 1; save(); } })),
      h("div", { class: "muted" }, t("settings.history.note"))),
    h("div", { class: "panel col" },
      h("label", { class: "check" }, h("input", { type: "checkbox", id: "set-serve", checked: s.auto_serve, onchange: (ev) => { s.auto_serve = ev.target.checked; save(); } }), t("settings.serve"))),
    h("div", { class: "panel col" },
      h("h2", null, t("settings.explorer")),
      h("div", { class: "muted" }, t("settings.explorer-note")),
      h("div", { class: "row" },
        h("span", { class: "badge", id: "explorer-state" }, explorer ? t("settings.explorer-on") : t("settings.explorer-off")),
        h("button", { class: "btn", "data-act": "explorer-install", disabled: !info.windows, onclick: (ev) => run(ev.target, async () => { await rpc("explorer:install"); go("settings"); }) }, t("settings.explorer-install")),
        h("button", { class: "btn", "data-act": "explorer-uninstall", disabled: !info.windows, onclick: (ev) => run(ev.target, async () => { await rpc("explorer:uninstall"); go("settings"); }) }, t("settings.explorer-uninstall")))),
  );
};
