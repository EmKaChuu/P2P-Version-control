//! P2P Version Control desktop app (Tauri 2). The page (../../frontend, plain HTML/CSS/JS) talks to Rust through one
//! command, `ipc(channel, args)`; channels are dispatched in `ops` (synchronous) and `netops` (network).
//!
//! Test overrides (debug builds): `P2P_HIDDEN_WINDOW=1` creates the window invisible, `P2P_OFFSCREEN_WINDOW=1` shows it
//! outside every monitor; `P2PVC_HOME` moves the data folder; `P2PVC_NO_SERVE=1` does not start the background node.

mod explorer;
mod netops;
mod ops;
mod registry;

use netops::{Emit, Net};
use ops::{Ctx, R};
use serde_json::{json, Value};
use std::sync::Arc;
use tauri::{Emitter, Manager, State, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_dialog::DialogExt;

pub struct App {
    ctx: Ctx,
    net: Arc<Net>,
    /// `--open <folder>` from the Explorer context menu.
    open: Option<String>,
    hidden: bool,
}

/// Channels the page may call; everything else is refused before dispatch.
fn is_allowed(channel: &str) -> bool {
    Net::is_net_channel(channel) || channel.starts_with("dialog:") || channel == "app:startup" || ops_channel(channel)
}

fn ops_channel(channel: &str) -> bool {
    const PREFIXES: &[&str] = &["app:", "repos:", "repo:", "roots:", "paths:", "join:", "friends:", "members:", "settings:", "explorer:"];
    PREFIXES.iter().any(|p| channel.starts_with(p))
}

/// Runs one channel. Separate from the Tauri command so tests and the smoke test can call it directly.
pub async fn dispatch(ctx: &Ctx, net: &Arc<Net>, emit: &Emit, channel: &str, args: Vec<Value>) -> R {
    if !is_allowed(channel) {
        return Err(format!("Kanał niedozwolony: {channel}"));
    }
    if Net::is_net_channel(channel) {
        return net.clone().call(ctx.clone(), emit.clone(), channel.to_string(), args).await;
    }
    let (c, ch) = (ctx.clone(), channel.to_string());
    let online = net.online_ids();
    let result = tauri::async_runtime::spawn_blocking(move || ops::dispatch(&c, &ch, &args)).await.map_err(|e| e.to_string())??;
    Ok(match channel {
        // Friends who are connected on any served repository.
        "friends:list" => mark_online(result, &online),
        _ => result,
    })
}

fn mark_online(list: Value, online: &[String]) -> Value {
    let mut list = list;
    if let Some(items) = list.as_array_mut() {
        for f in items {
            let on = f["id"].as_str().is_some_and(|id| online.iter().any(|o| o == id));
            f["online"] = json!(on);
        }
    }
    list
}

#[tauri::command]
async fn ipc(app: tauri::AppHandle, state: State<'_, App>, channel: String, args: Vec<Value>) -> Result<Value, String> {
    match channel.as_str() {
        "app:startup" => return Ok(json!({ "open": state.open, "hidden": state.hidden })),
        "dialog:pick-folder" => {
            // The native folder picker; blocks its own thread until the user answers.
            let picked = tauri::async_runtime::spawn_blocking(move || app.dialog().file().blocking_pick_folder()).await.map_err(|e| e.to_string())?;
            return Ok(json!(picked.map(|p| p.to_string())));
        }
        _ => {}
    }
    let handle = app.clone();
    let emit: Emit = Arc::new(move |name, payload| {
        let _ = handle.emit(name, payload);
    });
    dispatch(&state.ctx, &state.net, &emit, &channel, args).await
}

/// `--open <folder>` (the Explorer menu starts the app like this).
fn open_arg() -> Option<String> {
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--open" {
            return args.next();
        }
    }
    None
}

#[cfg(debug_assertions)]
fn test_flags() -> (bool, bool) {
    let on = |k: &str| std::env::var(k).is_ok_and(|v| v == "1");
    (on("P2P_HIDDEN_WINDOW"), on("P2P_OFFSCREEN_WINDOW"))
}

#[cfg(not(debug_assertions))]
fn test_flags() -> (bool, bool) {
    (false, false)
}

pub fn run() {
    let home = p2pvc_net::identity::home_dir();
    let (hidden, offscreen) = test_flags();
    let app_state = App { ctx: Ctx { home: home.clone() }, net: Arc::new(Net::new()), open: open_arg(), hidden };
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(app_state)
        .invoke_handler(tauri::generate_handler![ipc])
        .setup(move |app| {
            let mut window = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                .title("P2P Version Control")
                .inner_size(1180.0, 760.0)
                .min_inner_size(900.0, 560.0)
                .visible(!hidden)
                .data_directory(home.join("webview"));
            // Debug builds: extra WebView2 arguments (the smoke test's --remote-debugging-port).
            #[cfg(debug_assertions)]
            if let Ok(extra) = std::env::var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS") {
                window = window.additional_browser_args(&format!("--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection {extra}"));
            }
            if offscreen {
                window = window.focusable(false).skip_taskbar(true);
            }
            let main = window.build()?;
            if offscreen {
                // Shown only after it was moved away from every monitor.
                main.set_position(tauri::PhysicalPosition::new(-12000, -12000))?;
                if main.outer_position().map(|p| p.x <= -10000).unwrap_or(false) {
                    main.show()?;
                } else {
                    eprintln!("P2P_OFFSCREEN_WINDOW: the window did not move off-screen, it stays hidden");
                }
            }
            // The background node: serves the registered repositories while the app is open.
            let state = app.state::<App>();
            let no_serve = std::env::var("P2PVC_NO_SERVE").is_ok_and(|v| v == "1");
            if !no_serve && registry::Settings::load(&state.ctx.home).auto_serve {
                let (ctx, net, handle) = (state.ctx.clone(), state.net.clone(), app.handle().clone());
                tauri::async_runtime::spawn(async move {
                    let emit: Emit = Arc::new(move |name, payload| {
                        let _ = handle.emit(name, payload);
                    });
                    if let Err(e) = net.call(ctx, emit.clone(), "serve:start".into(), vec![]).await {
                        emit(netops::EVENT_SERVE, json!({ "running": false, "error": e }));
                    }
                });
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running the app");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_known_channels_pass() {
        for ok in ["repos:list", "net:fetch", "serve:status", "friends:add", "dialog:pick-folder", "app:startup", "explorer:install"] {
            assert!(is_allowed(ok), "{ok}");
        }
        for bad in ["fs:read", "shell:open", "", "core:window", "repoX:list"] {
            assert!(!is_allowed(bad), "{bad}");
        }
    }

    #[test]
    fn online_marks_friends() {
        let list = json!([{ "id": "aa", "online": false }, { "id": "bb", "online": false }]);
        let marked = mark_online(list, &["bb".to_string()]);
        assert_eq!((marked[0]["online"].clone(), marked[1]["online"].clone()), (json!(false), json!(true)));
    }
}
