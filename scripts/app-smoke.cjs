// Hidden-window smoke test of the desktop app (debug build). Never shows a window on the desktop:
//   P2P_HIDDEN_WINDOW=1 (invisible)   or, with --shots, P2P_OFFSCREEN_WINDOW=1 (placed outside every monitor so
//   WebView2 still renders and Page.captureScreenshot works). Uses a temp P2PVC_HOME, never %APPDATA%.
// Usage: node scripts/app-smoke.cjs [path-to-p2pvc-app.exe] [--shots <dir>] [--port 9333]
const { spawn } = require("node:child_process");
const fs = require("node:fs");
const path = require("node:path");

const args = process.argv.slice(2);
const opt = (name, def) => { const i = args.indexOf(name); return i >= 0 ? args[i + 1] : def; };
const exe = args.find((a) => a.endsWith(".exe")) || "D:\\funicular-sandbox\\p2pvc-app-target\\debug\\p2pvc-app.exe";
const shotsDir = opt("--shots", null);
const port = Number(opt("--port", 9333));
const tmpRoot = process.env.SMOKE_TMP || "D:\\funicular-sandbox\\profiles";
fs.mkdirSync(tmpRoot, { recursive: true });
const base = fs.mkdtempSync(path.join(tmpRoot, "p2pvc-smoke-"));
const home = path.join(base, "home");
const proj = path.join(base, "proj");
fs.mkdirSync(home, { recursive: true });

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
let failures = 0;
const check = (ok, what) => { console.log((ok ? "ok   " : "FAIL ") + what); if (!ok) failures++; };

async function main() {
  const child = spawn(exe, [], {
    env: { ...process.env, P2PVC_HOME: home, P2PVC_NO_SERVE: "1", P2P_HIDDEN_WINDOW: shotsDir ? "0" : "1", P2P_OFFSCREEN_WINDOW: shotsDir ? "1" : "0",
      WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port}` },
    stdio: "ignore",
  });
  try {
    let target;
    for (let i = 0; i < 80 && !target; i++) {
      await sleep(250);
      try { target = (await (await fetch(`http://127.0.0.1:${port}/json`)).json()).find((t) => t.type === "page"); } catch (_) {}
    }
    if (!target) throw new Error("no WebView2 debug target");
    const ws = new WebSocket(target.webSocketDebuggerUrl);
    await new Promise((r, j) => { ws.onopen = r; ws.onerror = j; });
    let id = 0; const pending = new Map();
    ws.onmessage = (m) => { const d = JSON.parse(m.data); if (d.id && pending.has(d.id)) { pending.get(d.id)(d); pending.delete(d.id); } };
    const cdp = (method, params) => new Promise((r) => { const n = ++id; pending.set(n, r); ws.send(JSON.stringify({ id: n, method, params })); });
    const ev = async (expr) => { const r = await cdp("Runtime.evaluate", { expression: expr, awaitPromise: true, returnByValue: true }); if (r.result.exceptionDetails) throw new Error(JSON.stringify(r.result.exceptionDetails.exception && r.result.exceptionDetails.exception.description)); return r.result.result.value; };
    const until = async (expr, what, ms = 8000) => { const t = Date.now(); while (Date.now() - t < ms) { if (await ev(expr).catch(() => false)) return true; await sleep(150); } check(false, "timeout: " + what); return false; };
    const shot = async (name) => { if (!shotsDir) return; fs.mkdirSync(shotsDir, { recursive: true }); const r = await cdp("Page.captureScreenshot", { format: "png" }); if (r.result && r.result.data) fs.writeFileSync(path.join(shotsDir, name + ".png"), Buffer.from(r.result.data, "base64")); };
    // set an input's value the way a user would, then fire the events the page listens to
    const type = (sel, v) => ev(`(()=>{const e=document.querySelector(${JSON.stringify(sel)});e.value=${JSON.stringify(v)};e.dispatchEvent(new Event('input',{bubbles:true}));e.dispatchEvent(new Event('change',{bubbles:true}));return true})()`);
    const click = (sel) => ev(`(()=>{const e=document.querySelector(${JSON.stringify(sel)});if(!e)return false;e.click();return true})()`);
    await cdp("Page.enable");
    if (shotsDir) await cdp("Emulation.setDeviceMetricsOverride", { width: 1180, height: 740, deviceScaleFactor: 1, mobile: false });

    // 1. repository list: empty, then create a repository in a new folder
    check(await until("!!document.querySelector('#repos-empty')", "empty repository list"), "empty repository list shown");
    await shot("1-repos-empty");
    await type("#main input", proj);
    await click("[data-act=init]");
    check(await until("!!document.querySelector('#repos-list')", "repository listed"), "init creates and lists the repository");

    // 2. repository view: new file shows as added, commit it
    fs.writeFileSync(path.join(proj, "hello.txt"), "hello\n");
    fs.mkdirSync(path.join(proj, "sub"));
    fs.writeFileSync(path.join(proj, "sub", "x.txt"), "x\n");
    await click("#repos-list .line");
    check(await until("!!document.querySelector('#file-tree [data-path=\"hello.txt\"][data-status=\"added\"]')", "added file in tree"), "file tree marks the new file as added");
    check(await ev("!!document.querySelector('#branch-select') && !!document.querySelector('#peer-count')"), "branch switcher and peer count present");
    await type("#commit-msg", "pierwszy commit");
    await click("[data-act=commit]");
    check(await until("!document.querySelector('#file-tree [data-status=\"added\"]') && !!document.querySelector('#file-tree [data-path=\"hello.txt\"]')", "clean after commit"), "commit succeeded, tree is clean");
    await shot("2-repo-changes");
    await click("[data-tab=history]");
    check(await until("document.querySelectorAll('#history-list .line').length === 1", "history"), "history lists the commit");
    await shot("3-repo-history");
    await click("[data-tab=paths]");
    check(await until("!!document.querySelector('#roots-table')", "paths tab"), "paths tab shows the roots table");
    await click("[data-act=scan]");
    check(await until("!!document.querySelector('#scan-report .panel')", "scan report"), "paths scan produces a report");
    await shot("4-repo-paths");
    await click("[data-tab=roles]");
    check(await until("!!document.querySelector('#members-list')", "roles tab"), "roles tab lists members (owner)");
    await shot("5-repo-roles");

    // 3. join wizard: a bad code is rejected, a valid repository code moves on to the folder step
    await click("[data-nav=join]");
    await type("#join-code", "nonsense");
    await click("[data-act=join-code-next]");
    await sleep(500);
    check(await ev("!document.querySelector('#join-repo') && document.querySelectorAll('.toast.error').length > 0"), "wizard rejects a bad code");
    const code = await ev("rpc('repo:invite', " + JSON.stringify(proj) + ").then(r => r.code)");
    await type("#join-code", code);
    await click("[data-act=join-code-next]");
    check(await until("!!document.querySelector('#join-repo')", "folder step"), "wizard accepts an invite code");
    await type("#main .row.grow input", path.join(base, "clone-target"));
    check(await until("(document.querySelector('#folder-info')||{}).textContent.length > 0", "folder info"), "wizard describes the chosen folder");
    await shot("6-join-folder");

    // 4. friends: my identity, own code refused, garbage refused
    await click("[data-nav=friends]");
    check(await until("!!document.querySelector('#my-fp') && document.querySelector('#my-fp').textContent.length === 19", "my fingerprint"), "friends screen shows my fingerprint");
    const mine = await ev("rpc('friends:me').then(m => m.code)");
    await type("#friend-code", mine);
    await click("[data-act=friend-check]");
    check(await until("document.querySelectorAll('.panel.bad').length > 0", "self refused"), "own code is refused");
    await type("#friend-code", "garbage");
    await click("[data-act=friend-check]");
    await sleep(400);
    check(await ev("document.querySelectorAll('.toast.error').length > 0"), "garbage friend code gives an error");
    await shot("7-friends");

    // 5. settings: theme switch persists
    await click("[data-nav=settings]");
    check(await until("!!document.querySelector('#set-theme')", "settings"), "settings screen");
    await ev("(()=>{const s=document.querySelector('#set-theme');s.value='light';s.dispatchEvent(new Event('change'));return true})()");
    check(await until("document.documentElement.dataset.theme === 'light'", "light theme"), "theme switches to light");
    await sleep(300);
    await shot("8-settings-light");
    check(JSON.parse(fs.readFileSync(path.join(home, "app-settings.json"), "utf8")).theme === "light", "theme saved in app-settings.json");
    await ev("(()=>{const s=document.querySelector('#set-theme');s.value='funicular';s.dispatchEvent(new Event('change'));return true})()");
    await until("document.documentElement.dataset.theme === 'funicular'", "funicular theme");
    await click("[data-nav=repos]");
    await until("!!document.querySelector('#repos-list')", "list again");
    await shot("9-repos-funicular");
    ws.close();
  } finally {
    child.kill();
    await sleep(800);
    try { fs.rmSync(base, { recursive: true, force: true }); } catch (_) {}
  }
}

main().then(() => { console.log(failures ? `${failures} check(s) FAILED` : "all checks passed"); process.exit(failures ? 1 : 0); }, (e) => { console.error("smoke error:", e.message); process.exit(2); });
