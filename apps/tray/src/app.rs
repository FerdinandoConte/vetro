//! The Tauri shell (Windows): the tray icon and menu, the one window, and the commands the
//! window's script calls. All behaviour lives in `core` and `conn`; this only connects them.

use std::sync::Mutex;
use std::time::Duration;
use tauri::image::Image;
use tauri::menu::{MenuBuilder, MenuItemBuilder};
use tauri::tray::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent};
use tokio::sync::{mpsc, oneshot};
use vetro_tray::conn::{self, Cmd};
use vetro_tray::core::{Core, Mode, UserAction, View};
use vetro_tray::icon;

struct Ui {
    cmds: mpsc::UnboundedSender<Cmd>,
    view: Mutex<View>,
}

impl Ui {
    fn act(&self, a: UserAction) {
        let _ = self.cmds.send(Cmd::User(a));
    }
}

#[tauri::command]
fn get_view(ui: State<'_, Ui>) -> View {
    ui.view
        .lock()
        .map(|v| v.clone())
        .unwrap_or_else(|e| e.into_inner().clone())
}

#[tauri::command]
fn pair_start(ui: State<'_, Ui>) {
    ui.act(UserAction::PairStart);
}

#[tauri::command]
fn pair_stop(ui: State<'_, Ui>) {
    ui.act(UserAction::PairStop);
}

#[tauri::command]
fn unpair(ui: State<'_, Ui>, fingerprint: String) {
    ui.act(UserAction::Unpair(fingerprint));
}

#[tauri::command]
fn set_bitrate(ui: State<'_, Ui>, kbps: i64) {
    ui.act(UserAction::SetBitrate(kbps));
}

fn show_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

/// Quits the tray only: the engine keeps running (ADR-0011). A visible QR is stopped first.
fn quit(app: &AppHandle) {
    let (ack, acked) = oneshot::channel();
    let sent = app.state::<Ui>().cmds.send(Cmd::Quit(ack)).is_ok();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if sent {
            let _ = tokio::time::timeout(Duration::from_secs(1), acked).await;
        }
        app.exit(0);
    });
}

/// Starts the headless engine next to this exe when the pipe does not exist (autostart runs only the
/// tray, so the engine has no console window to flash). Installed builds only: a dev tray never
/// starts an engine of its own. A second engine is harmless: the pipe's first-instance flag makes
/// it exit (ARCHITECTURE section 5.5).
async fn start_engine_if_absent() {
    use std::os::windows::process::CommandExt;
    use std::process::Stdio;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    if cfg!(debug_assertions) {
        return;
    }
    let absent = matches!(
        vetro_ipc::pipe::connect(vetro_ipc::PIPE_NAME).await,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound
    );
    let Ok(exe) = std::env::current_exe().map(|p| p.with_file_name("vetro-engine.exe")) else {
        return;
    };
    if absent && exe.exists() {
        let _ = std::process::Command::new(exe)
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

fn icon_for(mode: Mode) -> Image<'static> {
    Image::new_owned(icon::rgba(mode), icon::SIZE, icon::SIZE)
}

pub fn run() {
    let (cmds, cmd_rx) = mpsc::unbounded_channel();
    let result = tauri::Builder::default()
        .manage(Ui {
            cmds,
            view: Mutex::new(Core::new().view()),
        })
        .invoke_handler(tauri::generate_handler![
            get_view,
            pair_start,
            pair_stop,
            unpair,
            set_bitrate
        ])
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                // Closing the window keeps the tray; a visible QR dies with the window.
                api.prevent_close();
                let _ = window.hide();
                window.state::<Ui>().act(UserAction::PairStop);
            }
        })
        .setup(move |app| {
            let menu = MenuBuilder::new(app)
                .item(&MenuItemBuilder::with_id("open", "Open Vetro").build(app)?)
                .separator()
                .item(
                    &MenuItemBuilder::with_id("quit", "Quit tray (engine keeps running)")
                        .build(app)?,
                )
                .build()?;
            let tray: TrayIcon = TrayIconBuilder::with_id("vetro")
                .icon(icon_for(Mode::Stopped))
                .tooltip("Vetro")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "open" => show_window(app),
                    "quit" => quit(app),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        show_window(tray.app_handle());
                    }
                })
                .build(app)?;

            let handle = app.handle().clone();
            let shown = Mutex::new(None::<Mode>);
            let publish = move |v: &View| {
                if let Ok(mut cur) = handle.state::<Ui>().view.lock() {
                    *cur = v.clone();
                }
                let _ = handle.emit("view", v);
                let _ = tray.set_tooltip(Some(&v.headline));
                if let Ok(mut m) = shown.lock()
                    && *m != Some(v.mode)
                {
                    *m = Some(v.mode);
                    let _ = tray.set_icon(Some(icon_for(v.mode)));
                }
            };
            tauri::async_runtime::spawn(async move {
                start_engine_if_absent().await;
                conn::run(
                    || vetro_ipc::pipe::connect(vetro_ipc::PIPE_NAME),
                    cmd_rx,
                    publish,
                )
                .await
            });
            Ok(())
        })
        .run(tauri::generate_context!());
    if let Err(e) = result {
        eprintln!("vetro-tray: {e}");
        std::process::exit(1);
    }
}
