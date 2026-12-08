"use strict";

// Screen 5: my identity, adding friends with fingerprint verification, the friend list.
App.views.friends = async function (root) {
  const [me, list] = await Promise.all([rpc("friends:me"), rpc("friends:list")]);
  const redraw = () => go("friends");
  const addBox = h("div", { id: "friend-add-result" });
  const code = h("input", { type: "text", id: "friend-code", placeholder: "p2pvc1-…", "aria-label": t("friends.add-code") });
  const name = h("input", { type: "text", id: "friend-name", placeholder: t("friends.add-name"), "aria-label": t("friends.add-name") });

  // Step 1: decode and show the fingerprint. Nothing is saved until the user confirms the comparison.
  const check = h("button", { class: "btn", "data-act": "friend-check", onclick: (ev) => run(ev.target, async () => {
    addBox.replaceChildren();
    const p = await rpc("friends:preview", code.value);
    if (p.is_self) { addBox.replaceChildren(h("div", { class: "panel bad" }, t("friends.is-self"))); return; }
    const verified = h("input", { type: "checkbox", id: "friend-verified" });
    const confirm = h("button", { class: "btn primary", "data-act": "friend-confirm", disabled: true, onclick: (e2) => run(e2.target, async () => {
      await rpc("friends:add", code.value, name.value, verified.checked);
      toast(t("friends.added"), "ok");
      redraw();
    }) }, t("friends.confirm"));
    verified.addEventListener("change", () => { confirm.disabled = !verified.checked; });
    addBox.replaceChildren(h("div", { class: "panel" },
      h("h2", null, t("friends.verify-title")),
      h("div", { class: "fp", id: "friend-fp" }, p.fingerprint),
      h("div", { class: "muted" }, t("friends.verify-help")),
      p.already ? h("div", { class: "st-modified" }, t("friends.already")) : null,
      h("label", { class: "check" }, verified, t("friends.verify-ok")),
      h("div", { class: "row" }, confirm)));
  }) }, t("friends.check"));

  root.append(
    h("h1", null, t("friends.title")), h("div", { class: "sub" }, t("friends.sub")),
    h("div", { class: "panel" },
      h("h2", null, t("friends.me")),
      h("div", { class: "muted" }, t("friends.my-fp")), h("div", { class: "fp", id: "my-fp" }, me.fingerprint),
      h("div", { class: "muted" }, t("friends.my-id")), h("div", { class: "big-code", id: "my-id" }, me.id),
      h("div", { class: "muted" }, t("friends.my-code")), h("div", { class: "big-code", id: "my-code" }, me.code),
      h("div", { class: "row" }, h("button", { class: "btn", "data-act": "copy-code", onclick: () => copyText(me.code) }, t("common.copy")))),
    h("div", { class: "panel" }, h("h2", null, t("friends.add")), h("div", { class: "row grow" }, code, name, check), addBox),
    h("h2", null, t("friends.list")),
    list.length === 0
      ? h("div", { class: "empty", id: "friends-empty" }, t("friends.none"))
      : h("div", { class: "list", id: "friends-list" }, list.map((f) => h("div", { class: "line", "data-id": f.id },
          h("span", { class: "dot " + (f.online ? "on" : ""), title: f.online ? t("friends.online") : t("friends.offline") }),
          h("div", { class: "main" }, h("strong", null, f.name), h("span", { class: "muted mono" }, "  " + f.fingerprint)),
          h("span", { class: "badge" }, f.online ? t("friends.online") : t("friends.offline")),
          f.verified ? h("span", { class: "badge st-added" }, t("friends.verified")) : h("button", { class: "btn small", onclick: (ev) => run(ev.target, async () => { await rpc("friends:verify", f.id); redraw(); }) }, t("friends.mark-verified")),
          h("button", { class: "btn small danger", onclick: (ev) => { if (confirm(t("friends.remove-confirm", { name: f.name }))) run(ev.target, async () => { await rpc("friends:remove", f.id); redraw(); }); } }, t("common.remove"))))),
  );
};
