"use strict";

// Screen 1: the list of local repositories.
App.views.repos = async function (root) {
  const list = h("div");
  const field = folderInput("", t("repos.folder-placeholder"));
  const add = h("button", { class: "btn", "data-act": "add", onclick: (ev) => run(ev.target, async () => {
    await rpc("repos:add", field.input.value);
    toast(t("repos.added"), "ok");
    field.input.value = "";
    await load();
  }) }, t("repos.add"));
  const init = h("button", { class: "btn primary", "data-act": "init", onclick: (ev) => run(ev.target, async () => {
    await rpc("repos:init", field.input.value);
    toast(t("repos.created"), "ok");
    field.input.value = "";
    await load();
    rpc("serve:refresh").catch(() => {});
  }) }, t("repos.init"));

  root.append(
    h("h1", null, t("repos.title")),
    h("div", { class: "sub" }, t("repos.sub")),
    h("div", { class: "panel" }, field.row, h("div", { class: "row", style: null }, add, init)),
    list,
  );

  async function load() {
    const repos = await rpc("repos:list");
    list.replaceChildren(
      repos.length === 0
        ? h("div", { class: "empty", id: "repos-empty" }, t("repos.empty"))
        : h("div", { class: "list", id: "repos-list" }, repos.map((r) => h("div", { class: "line click", "data-path": r.path, onclick: () => r.is_repo && go("repo", { path: r.path }) },
            h("div", { class: "main" }, h("strong", null, r.name), " ", h("span", { class: "muted mono" }, r.path)),
            !r.exists ? h("span", { class: "badge" }, t("repos.missing")) : !r.is_repo ? h("span", { class: "badge" }, t("repos.not-repo")) : h("span", { class: "badge" }, r.branch || "-"),
            h("button", { class: "btn small", title: t("repos.forget-note"), onclick: (ev) => { ev.stopPropagation(); run(ev.target, async () => { await rpc("repos:remove", r.path); await load(); rpc("serve:refresh").catch(() => {}); }); } }, t("repos.forget")),
          ))),
    );
  }
  await load();
};
