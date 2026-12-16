//! Opt-in window hiding. Quitting from the tray uses the normal agent shutdown path.

use crate::{Http, UiError, agent_data_dir, agent_request};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::{
    AppHandle, Emitter, Manager, Window, WindowEvent,
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
};

const ID: &str = "ncompute";
pub struct Preferences(Mutex<bool>);

impl Preferences {
    pub fn load() -> Self {
        Self(Mutex::new(
            std::fs::read(agent_data_dir().join("keep-in-tray")).is_ok_and(|value| value == b"1"),
        ))
    }
}

#[tauri::command]
pub fn tray_preference(app: AppHandle, enabled: Option<bool>) -> Result<bool, UiError> {
    if app.tray_by_id(ID).is_none() {
        return Err(UiError::new(
            "TRAY_UNAVAILABLE",
            "The system tray is unavailable.",
            None,
        ));
    }
    let state = app.state::<Preferences>();
    let mut keep = state.0.lock();
    if let Some(enabled) = enabled {
        let dir = agent_data_dir();
        std::fs::create_dir_all(&dir)
            .and_then(|()| {
                std::fs::write(dir.join("keep-in-tray"), if enabled { b"1" } else { b"0" })
            })
            .map_err(|e| {
                UiError::new(
                    "TRAY_SETTINGS",
                    format!("Could not save the tray preference: {e}"),
                    None,
                )
            })?;
        *keep = enabled;
    }
    Ok(*keep)
}

/// Tell the page whether it can be seen, when that changes. WebView2 calls a minimized window,
/// or one hidden in the tray, "visible", and the app would keep drawing and asking at full speed.
fn report_visible(window: &Window, shown: bool) {
    static SHOWN: AtomicBool = AtomicBool::new(true);
    if SHOWN.swap(shown, Ordering::Relaxed) != shown {
        let _ = window.emit("window-visible", shown);
    }
}

pub fn window_event(window: &Window, event: &WindowEvent) {
    if window.label() == "main"
        && matches!(event, WindowEvent::Resized(_) | WindowEvent::Focused(_))
    {
        report_visible(
            window,
            window.is_visible().unwrap_or(true) && !window.is_minimized().unwrap_or(false),
        );
    }
    if let WindowEvent::CloseRequested { api, .. } = event
        && window.label() == "main"
        && window.app_handle().tray_by_id(ID).is_some()
        && *window.state::<Preferences>().0.lock()
        && window.hide().is_ok()
    {
        report_visible(window, false);
        api.prevent_close();
    }
}

pub fn install(app: &AppHandle) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "Open Ncompute", true, None::<&str>)?;
    let invite = MenuItem::with_id(app, "invite", "Get a join code…", true, None::<&str>)?;
    let pause = MenuItem::with_id(app, "pause", "Pause sharing", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit Ncompute", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &invite, &pause, &quit])?;
    let mut tray = TrayIconBuilder::with_id(ID)
        .tooltip("Ncompute")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_tray_icon_event(|tray, event| {
            if matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
            ) {
                show(tray.app_handle());
            }
        })
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => show(app),
            "invite" => run(app, true),
            "pause" => run(app, false),
            "quit" => {
                *app.state::<Preferences>().0.lock() = false;
                app.exit(0);
            }
            _ => {}
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(())
}

fn show(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

fn run(app: &AppHandle, invite: bool) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let result = if invite {
            invitation(&app).await
        } else {
            agent_request(
                app.state::<Http>(),
                "POST".into(),
                "/v1/sharing/pause".into(),
                None,
            )
            .await
        };
        match result {
            Ok(value) if invite => {
                show(&app);
                let _ = app.emit("tray-feedback", value);
            }
            Err(error) => {
                show(&app);
                let _ = app.emit("tray-feedback", json!({ "error": error.message }));
            }
            _ => {}
        }
    });
}

async fn invitation(app: &AppHandle) -> Result<Value, UiError> {
    let list = agent_request(app.state::<Http>(), "GET".into(), "/v1/rooms".into(), None).await?;
    let rooms: Vec<nc_api::control::RoomView> = serde_json::from_value(list)
        .map_err(|e| UiError::new("TRAY_INVITE", e.to_string(), None))?;
    let mut owned = rooms.iter().filter(|room| room.my_role.can_manage());
    let room = owned.next().ok_or_else(|| {
        UiError::new(
            "TRAY_INVITE",
            "Create a group or sign in with permission to invite computers.",
            None,
        )
    })?;
    if owned.next().is_some() {
        return Ok(json!({ "groups": true }));
    }
    let code = agent_request(
        app.state::<Http>(),
        "POST".into(),
        format!("/v1/rooms/{}/join-code", room.id),
        None,
    )
    .await?;
    Ok(json!({ "room": room.name, "code": code }))
}
