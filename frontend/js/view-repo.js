"use strict";

// Screens 2, 4 (paths) and the roles part of 5: one repository with tabs.
App.views.repo = async function (root, { path, tab }) {
  const body = h("div");
  const header = h("div");
  const current = tab || "changes";
  const tabs = ["changes", "history", "paths", "roles"];
  root.append(
    h("div", { class: "row" }, h("button", { class: "btn small", onclick: () => go("repos") }, "←"), h("h1", null, path.split(/[\\/]/).filter(Boolean).pop() || path)),
    h("div", { class: "sub mono" }, path),
    header,
    h("div", { class: "tabs" }, tabs.map((id) => h("button", { class: id === current ? "active" : "", "data-tab": id, onclick: () => go("repo", { path, tab: id }) }, t("repo.tab." + id)))),
    body,
  );
  const draw = { changes: drawChanges, history: drawHistory, paths: drawPaths, roles: drawRoles }[current];
  await draw(body, header, path);
};

function peerCount(path) {
  const r = (App.serve.repos || []).find((x) => x.path.toLowerCase() === path.toLowerCase());
  return r ? r.peers.length : 0;
}

// ---------------------------------------------------------------- changes

async function drawChanges(body, header, path) {
  const [st, branches] = await Promise.all([rpc("repo:status", path), rpc("repo:branches", path)]);
  const sel = h("select", { "aria-label": t("repo.branch"), id: "branch-select", onchange: async () => {
    const force = !st.clean && confirm(t("repo.switch-force"));
    if (!st.clean && !force) { sel.value = st.branch; return; }
    await run(null, () => rpc("repo:branch-switch", path, sel.value, force));
    go("repo", { path });
  } }, branches.map((b) => h("option", { value: b.name, selected: b.current }, b.name)));
  const newName = h("input", { type: "text", placeholder: t("repo.branch-new"), "aria-label": t("repo.branch-new") });
  const peers = h("span", { class: "badge", id: "peer-count" }, `${t("repo.peers")}: ${peerCount(path)}`);
  const out = h("div");

  const net = (pull) => (ev) => run(ev.target, async () => {
    out.replaceChildren(h("div", { class: "panel" }, h("div", null, t("join.working")), h("div", { class: "progress" }, h("i"))));
    try {
      const r = await rpc(pull ? "net:pull" : "net:fetch", path);
      out.replaceChildren(h("div", { class: "panel" },
        h("div", null, t("repo.fetch-done", r.stats)),
        r.remote.map((b) => h("div", { class: "muted mono" }, `${b.peer}/${b.branch} ${b.tip} - ${t("repo.relation." + b.relation)}`)),
        r.updates.map((u) => h("div", { class: "mono" }, `${u.branch}: ${u.outcome.startsWith("diverged") ? t("repo.update.diverged") : u.outcome}`)),
        r.errors.map((e) => h("div", { class: "st-conflict" }, e))));
      if (pull) go("repo", { path });
    } catch (e) { out.replaceChildren(); throw e; }
  });

  header.append(h("div", { class: "row" },
    h("span", { class: "muted" }, t("repo.branch") + ":"), sel,
    newName, h("button", { class: "btn small", "data-act": "branch-create", onclick: (ev) => run(ev.target, async () => { await rpc("repo:branch-create", path, newName.value); go("repo", { path }); }) }, t("repo.branch-create")),
    h("span", { class: "spacer", style: null }),
    peers,
    h("button", { class: "btn", "data-act": "fetch", onclick: net(false) }, t("repo.fetch")),
    h("button", { class: "btn", "data-act": "pull", onclick: net(true) }, t("repo.pull")),
  ), out);

  const msg = h("textarea", { id: "commit-msg", placeholder: t("repo.commit-message"), "aria-label": t("repo.commit-message") });
  const commit = h("button", { class: "btn primary", "data-act": "commit", disabled: st.clean, onclick: (ev) => run(ev.target, async () => {
    const r = await rpc("repo:commit", path, msg.value);
    toast(t("repo.committed", { id: r.short }), "ok");
    rpc("serve:refresh").catch(() => {});
    go("repo", { path });
  }) }, t("repo.commit"));
  const counts = st.counts;
  body.append(
    h("div", { class: "panel" }, msg, h("div", { class: "row" }, commit,
      ["modified", "added", "deleted", "locked", "conflict"].filter((k) => counts[k] > 0).map((k) => h("span", { class: "badge st-" + k }, `${t("status." + k)}: ${counts[k]}`)),
      st.clean ? h("span", { class: "muted" }, t("repo.clean")) : null)),
    h("h2", null, t("repo.files")),
    fileTree(st.files),
    st.truncated ? h("div", { class: "muted" }, t("repo.truncated")) : null,
  );
}

const STATUS_TAG = { modified: "M", added: "A", deleted: "D", locked: "L", conflict: "!", clean: "" };

/** A collapsible tree built from the flat file list. */
function fileTree(files) {
  const rootNode = { dirs: new Map(), files: [] };
  for (const f of files) {
    const parts = f.path.split("/");
    let node = rootNode;
    for (const part of parts.slice(0, -1)) {
      if (!node.dirs.has(part)) node.dirs.set(part, { dirs: new Map(), files: [], changed: false });
      node = node.dirs.get(part);
      if (f.status !== "clean") node.changed = true;
    }
    node.files.push({ name: parts[parts.length - 1], f });
  }
  const box = h("div", { class: "tree", id: "file-tree" });
  const MAX_ROWS = 4000;
  let rows = 0;
  function draw(node, depth, parent, open) {
    for (const [name, sub] of [...node.dirs.entries()].sort((a, b) => a[0].localeCompare(b[0]))) {
      if (rows++ > MAX_ROWS) return;
      const holder = h("div", { style: null });
      const isOpen = { v: depth < 1 || sub.changed };
      const label = h("div", { class: "node dir" });
      const setLabel = () => label.replaceChildren(h("span", { class: "tag" }, isOpen.v ? "▾" : "▸"), name + "/");
      const kids = h("div");
      const fill = () => { kids.replaceChildren(); if (isOpen.v) draw(sub, depth + 1, kids); };
      label.style.paddingLeft = 10 + depth * 16 + "px";
      label.addEventListener("click", () => { isOpen.v = !isOpen.v; setLabel(); fill(); });
      setLabel(); fill();
      holder.append(label, kids);
      parent.append(holder);
    }
    for (const { name, f } of node.files.sort((a, b) => a.name.localeCompare(b.name))) {
      if (rows++ > MAX_ROWS) return;
      const status = f.locked ? "locked" : f.status;
      const row = h("div", { class: "node st-" + status, "data-path": f.path, "data-status": status }, h("span", { class: "tag" }, STATUS_TAG[status] || ""), name);
      row.style.paddingLeft = 10 + depth * 16 + 18 + "px";
      parent.append(row);
    }
  }
  draw(rootNode, 0, box);
  return box;
}

// ---------------------------------------------------------------- history

async function drawHistory(body, header, path) {
  const log = await rpc("repo:log", path);
  body.append(log.length === 0
    ? h("div", { class: "empty" }, t("repo.no-history"))
    : h("div", { class: "list", id: "history-list" }, log.map((c) => h("div", { class: "line" },
        h("span", { class: "mono muted" }, c.short),
        h("div", { class: "main" }, c.message.split("\n")[0]),
        h("span", { class: "muted mono" }, c.author),
        h("span", { class: "muted" }, fmtTime(c.time)),
        h("span", { class: "badge" }, c.signed ? t("repo.signed") : t("repo.unsigned"))))));
}

// ---------------------------------------------------------------- paths (screen 4)

async function drawPaths(body, header, path) {
  const [roots, sugg] = await Promise.all([rpc("roots:list", path), rpc("roots:suggest", path)]);
  const redraw = () => go("repo", { path, tab: "paths" });
  const report = h("div", { id: "scan-report" });

  body.append(h("h2", null, t("paths.title")), rootsTable(path, roots, redraw), h("h2", null, t("paths.suggest")), suggestionList(path, sugg, redraw));

  const searchField = folderInput("", t("common.folder"));
  body.append(
    h("h2", null, t("paths.search")),
    roots.search.map((s) => h("div", { class: "mono muted" }, s)),
    h("div", { class: "row grow" }, searchField.row, h("button", { class: "btn", onclick: (ev) => run(ev.target, async () => { await rpc("roots:search-add", path, searchField.input.value); redraw(); }) }, t("paths.search-add"))),
    h("h2", null, t("paths.scan")),
    h("div", { class: "row" },
      h("button", { class: "btn", "data-act": "scan", onclick: (ev) => run(ev.target, async () => drawReport(report, path, await rpc("paths:scan", path, false))) }, t("paths.scan")),
      h("button", { class: "btn", "data-act": "scan-missing", onclick: (ev) => run(ev.target, async () => drawReport(report, path, await rpc("paths:scan", path, true))) }, t("paths.scan-missing")),
      h("span", { class: "muted" }, t("paths.scan-hint"))),
    report,
  );
}

/** Token table. Also used by the join wizard. `exists` false rows are highlighted. */
function rootsTable(path, roots, onSaved) {
  return h("div", { class: "list", id: "roots-table" }, roots.roots.map((r) => {
    const input = h("input", { type: "text", value: r.path || "", "aria-label": r.token, placeholder: t("paths.unmapped") });
    const isProject = r.token === "PROJECT";
    return h("div", { class: "line" + (!r.exists ? " missing" : ""), "data-token": r.token },
      h("strong", { class: "mono", style: null }, r.token),
      h("div", { class: "main" }, isProject ? h("span", { class: "mono" }, r.path) : input, r.description ? h("div", { class: "muted" }, r.description) : null),
      isProject ? null : h("button", { class: "btn small", onclick: (ev) => run(ev.target, async () => { await rpc("roots:set", path, r.token, input.value); toast(t("settings.saved"), "ok"); onSaved(); }) }, t("paths.save")));
  }));
}

function suggestionList(path, sugg, onSaved) {
  if (!sugg.length) return h("div", { class: "muted" }, t("paths.suggest-none"));
  return h("div", { class: "list", id: "suggest-list" }, sugg.map((g) => h("div", { class: "line", "data-token": g.token },
    h("strong", { class: "mono" }, g.token),
    h("div", { class: "main mono" }, g.path, h("span", { class: "muted" }, `  (${g.references} / ${g.files})`)),
    h("button", { class: "btn small", onclick: (ev) => run(ev.target, async () => { await rpc("roots:set", path, g.token, g.path); onSaved(); }) }, t("paths.use")))));
}

function drawReport(box, path, r) {
  box.replaceChildren(
    h("div", { class: "panel" }, t("paths.report", r)),
    r.unmapped.length ? h("div", { class: "panel warn" }, t("paths.unmapped") + ": " + r.unmapped.join(", ")) : null,
    r.files.map((f) => h("div", { class: "panel" },
      h("strong", { class: "mono" }, f.rel), f.binary ? h("span", { class: "badge" }, "binary") : null,
      f.refs.map((x) => h("div", { class: "col" },
        h("div", { class: "row" }, h("span", { class: "badge" }, x.token ? `${t("paths.class." + x.class)} [${x.token}]` : t("paths.class." + x.class)), h("span", { class: "mono " + (x.missing ? "missing" : "") }, x.text), x.missing ? h("b", { class: "st-conflict" }, t("paths.missing")) : null),
        x.candidates.map((c) => h("div", { class: "row", style: null },
          h("span", { class: "muted" }, "→ " + t("paths.candidate") + ":"), h("span", { class: "mono" }, c.path),
          h("span", { class: "badge" }, c.can_fix ? t("paths.exact") : c.confidence),
          c.can_fix ? h("button", { class: "btn small primary", "data-act": "fix", onclick: (ev) => run(ev.target, async () => { await rpc("paths:fix", path, x.native, c.path); toast(t("paths.fixed"), "ok"); ev.target.disabled = true; }) }, t("paths.fix")) : null)))))),
  );
}

// ---------------------------------------------------------------- roles (owner assigns repo roles to friends)

async function drawRoles(body, header, path) {
  const [m, friends] = await Promise.all([rpc("members:list", path), rpc("friends:list")]);
  const redraw = () => go("repo", { path, tab: "roles" });
  if (!m.has_info) {
    body.append(h("div", { class: "panel warn" }, t("roles.no-info")), h("button", { class: "btn primary", onclick: (ev) => run(ev.target, async () => { await rpc("repo:invite", path); redraw(); }) }, t("repo.invite")));
    return;
  }
  const owner = m.my_role === "owner";
  body.append(h("h2", null, t("roles.title")), owner ? null : h("div", { class: "panel warn" }, t("roles.only-owner")));
  const roleSelect = (id, role) => h("select", { disabled: !owner, "aria-label": id, onchange: (ev) => run(null, async () => { await rpc("members:set", path, id, ev.target.value); redraw(); }) },
    ["owner", "write", "read"].map((r) => h("option", { value: r, selected: r === role }, t("roles." + r))));
  body.append(h("div", { class: "list", id: "members-list" }, m.members.map((x) => h("div", { class: "line", "data-id": x.id },
    h("div", { class: "main" }, h("strong", null, x.name || (x.is_me ? t("roles.me") : x.id.slice(0, 8))), " ", x.is_me && x.name ? t("roles.me") : "", h("span", { class: "muted mono" }, "  " + x.fingerprint)),
    roleSelect(x.id, x.role),
    owner && !x.is_me ? h("button", { class: "btn small danger", onclick: (ev) => run(ev.target, async () => { await rpc("members:remove", path, x.id); redraw(); }) }, t("common.remove")) : null))));
  if (owner) {
    const pick = h("select", { id: "role-friend" }, h("option", { value: "" }, t("roles.pick-friend")), friends.filter((f) => !m.members.some((x) => x.id === f.id)).map((f) => h("option", { value: f.id }, f.name)));
    const role = h("select", { id: "role-new" }, ["write", "read", "owner"].map((r) => h("option", { value: r }, t("roles." + r))));
    body.append(h("h2", null, t("roles.add")), h("div", { class: "row" }, pick, role,
      h("button", { class: "btn primary", "data-act": "role-add", onclick: (ev) => run(ev.target, async () => { if (pick.value) { await rpc("members:set", path, pick.value, role.value); redraw(); } }) }, t("roles.set"))),
      h("div", { class: "muted" }, t("roles.note")));
  }
  const inviteOut = h("div");
  body.append(h("h2", null, t("repo.invite")), h("div", { class: "muted" }, t("repo.invite-note")),
    h("button", { class: "btn", onclick: (ev) => run(ev.target, async () => {
      const r = await rpc("repo:invite", path);
      inviteOut.replaceChildren(h("div", { class: "big-code", id: "repo-invite" }, r.code), h("button", { class: "btn small", onclick: () => copyText(r.code) }, t("common.copy")));
    }) }, t("repo.invite")), inviteOut);
}
