"use strict";

// Start: settings (theme, language), the network state, then the first screen
// (the repository from the Explorer menu's `--open <folder>`, or the repository list).
(async function main() {
  App.settings = { theme: "default", lang: "pl", history_mode: "all", history_keep: 20, auto_serve: true };
  try {
    applySettings(await rpc("settings:get"));
    App.info = await rpc("app:info");
  } catch (_) { /* running outside Tauri: defaults */ }

  onEvent("p2pvc:serve", (st) => { App.serve = st || { running: false }; renderNav(); });
  rpc("serve:status").then((st) => { App.serve = st; renderNav(); }).catch(() => {});
  // The peer counts change while the app runs: refresh them for the repository screens.
  setInterval(() => rpc("serve:status").then((st) => {
    const before = JSON.stringify(App.serve);
    App.serve = st;
    if (JSON.stringify(st) !== before) {
      renderNav();
      const badge = document.getElementById("peer-count");
      if (badge && App.params && App.params.path) badge.textContent = `${t("repo.peers")}: ${peerCount(App.params.path)}`;
    }
  }).catch(() => {}), 5000);

  let open = null;
  try { open = (await rpc("app:startup")).open; } catch (_) {}
  if (open) {
    // From the Explorer menu: register when it is a repository, then show it.
    const added = await rpc("repos:add", open).catch(() => null);
    if (added) return go("repo", { path: added.path });
  }
  go("repos");
})();
