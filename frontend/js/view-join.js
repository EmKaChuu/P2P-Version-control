"use strict";

// Screen 3: join a repository. Code -> folder (clone or compare) -> root mapping -> done.
App.views.join = async function (root) {
  const state = { step: 0, code: "", parsed: null, folder: "", inspect: null, timeout: 60, result: null, differs: null };
  const box = h("div");
  root.append(h("h1", null, t("join.title")), h("div", { class: "sub" }, t("join.sub")), box);

  const stepNames = ["join.step.code", "join.step.folder", "join.step.roots", "join.step.done"];
  const steps = () => h("div", { class: "steps" }, stepNames.map((k, i) => h("div", { class: "s" + (i === state.step ? " cur" : i < state.step ? " done" : "") }, `${i + 1}. ${t(k)}`)));
  const draw = () => {
    box.replaceChildren(steps());
    [stepCode, stepFolder, stepRoots, stepDone][state.step]();
  };

  function stepCode() {
    const input = h("textarea", { id: "join-code", placeholder: "p2pvc1-…", "aria-label": t("join.code") }, state.code);
    box.append(h("div", { class: "panel" }, h("label", { class: "field" }, t("join.code"), input),
      h("div", { class: "row" }, h("button", { class: "btn primary", "data-act": "join-code-next", onclick: (ev) => run(ev.target, async () => {
        state.code = input.value.trim();
        state.parsed = await rpc("join:parse", state.code);
        state.step = 1;
        draw();
      }) }, t("common.next")))));
  }

  function stepFolder() {
    const info = h("div", { id: "folder-info", class: "muted" });
    const field = folderInput(state.folder, t("repos.folder-placeholder"), async (v) => {
      state.folder = v;
      state.inspect = v.trim() ? await rpc("join:inspect", v).catch(() => null) : null;
      const i = state.inspect;
      info.textContent = !i ? "" : i.is_repo ? t("join.folder-repo") : !i.exists ? t("join.folder-new") : i.empty ? t("join.folder-empty") : t("join.folder-nonempty", { n: i.entries });
    });
    const p = state.parsed;
    const timeout = h("input", { type: "text", value: String(state.timeout), "aria-label": t("join.timeout"), size: 4 });
    const out = h("div");
    const start = async (ev, force) => run(ev.target, async () => {
      state.timeout = Number(timeout.value) || 60;
      out.replaceChildren(h("div", { class: "panel" }, h("div", { id: "join-progress" }, t("join.working")), h("div", { class: "progress" }, h("i"))));
      try {
        state.result = await rpc("net:clone", state.code, state.folder, !!force, [], state.timeout);
        state.differs = null;
        state.step = 2;
        draw();
      } catch (e) {
        out.replaceChildren();
        const text = String(e && e.message ? e.message : e);
        // The library refuses to clone over differing files before it writes anything; ask the user what to do.
        if (/differ|exist|conflict|overwrite/i.test(text)) {
          out.replaceChildren(h("div", { class: "panel warn", id: "join-differs" }, h("strong", null, t("join.differs")), h("div", { class: "mono muted" }, t("join.differs-detail") + " " + text),
            h("div", { class: "row" }, h("button", { class: "btn danger", "data-act": "join-force", onclick: (e2) => start(e2, true) }, t("join.overwrite")))));
        } else throw e;
      }
    });
    box.append(h("div", { class: "panel" },
      h("div", { class: "row" }, h("span", { class: "badge", id: "join-repo" }, t("join.recognised", { id: p.repo_id.slice(0, 12) })), p.inviter ? h("span", { class: "badge" }, t("join.inviter", { fp: p.inviter_fingerprint })) : null),
      p.inviter && !p.inviter_is_friend ? h("div", { class: "muted" }, t("join.inviter-not-friend")) : null,
      h("h2", null, t("join.folder")), field.row, info,
      h("div", { class: "row" }, h("label", { class: "field" }, t("join.timeout"), timeout)),
      h("div", { class: "row" },
        h("button", { class: "btn", onclick: () => { state.step = 0; draw(); } }, t("common.back")),
        h("button", { class: "btn primary", "data-act": "join-start", onclick: (ev) => start(ev, false) }, t("join.start"))),
      out));
    if (state.folder) field.input.dispatchEvent(new Event("input"));
  }

  async function stepRoots() {
    const path = state.result.path;
    const [roots, sugg] = await Promise.all([rpc("roots:list", path), rpc("roots:suggest", path)]);
    const declared = roots.roots.filter((r) => r.token !== "PROJECT");
    const inputs = new Map();
    const hint = new Map(sugg.map((g) => [g.token, g.path]));
    box.append(h("h2", null, t("join.roots-title")), h("div", { class: "sub" }, t("join.roots-sub")));
    if (!declared.length) {
      box.append(h("div", { class: "panel" }, t("join.roots-none")), h("button", { class: "btn primary", onclick: () => { state.step = 3; draw(); } }, t("common.next")));
      return;
    }
    const table = h("div", { class: "list", id: "join-roots" }, declared.map((r) => {
      const suggested = hint.get(r.token) || "";
      const input = h("input", { type: "text", value: r.path || "", placeholder: suggested || t("paths.unmapped"), "aria-label": r.token });
      inputs.set(r.token, input);
      const pickBtn = h("button", { class: "btn small", onclick: async () => { const d = await run(null, () => rpc("dialog:pick-folder")); if (d) { input.value = d; mark(); } } }, t("common.pick"));
      const useBtn = suggested ? h("button", { class: "btn small", onclick: () => { input.value = suggested; mark(); } }, t("paths.use") + ": " + suggested) : null;
      const line = h("div", { class: "line", "data-token": r.token }, h("strong", { class: "mono" }, r.token), h("div", { class: "main" }, input, r.description ? h("div", { class: "muted" }, r.description) : null), useBtn, pickBtn, h("span", { class: "muted", "data-hint": "1" }));
      const mark = async () => {
        const v = input.value.trim();
        const ok = v && (await rpc("join:inspect", v).then((i) => i.exists).catch(() => false));
        line.classList.toggle("missing", !ok);
        line.querySelector("[data-hint]").textContent = ok ? "" : t("join.roots-missing");
      };
      input.addEventListener("input", mark);
      mark();
      return line;
    }));
    box.append(table, h("div", { class: "row" },
      h("button", { class: "btn", onclick: () => { state.step = 3; draw(); } }, t("join.roots-skip")),
      h("button", { class: "btn primary", "data-act": "roots-apply", onclick: (ev) => run(ev.target, async () => {
        for (const [token, input] of inputs) if (input.value.trim()) await rpc("roots:set", path, token, input.value.trim());
        await rpc("roots:reapply", path);
        state.step = 3;
        draw();
      }) }, t("join.roots-apply"))));
  }

  function stepDone() {
    box.append(h("div", { class: "panel" }, h("div", { id: "join-done" }, t("join.done", { path: state.result.path })),
      h("button", { class: "btn primary", onclick: () => go("repo", { path: state.result.path }) }, t("join.open"))));
  }

  draw();
};
