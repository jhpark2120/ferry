use crate::model::AppState;
use std::sync::{atomic::Ordering, Arc};
use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager,
};

pub fn show(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}
pub fn install(app: &tauri::App) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "show", "Ferry 열기", true, None::<&str>)?;
    let status_item = MenuItem::with_id(app, "status", "연결 확인 중", false, None::<&str>)?;
    let active = MenuItem::with_id(app, "active", "전송 관리", true, None::<&str>)?;
    let settings = MenuItem::with_id(app, "settings", "설정", true, None::<&str>)?;
    let toggle = MenuItem::with_id(app, "receive", "수신 끄기", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Ferry 종료", true, None::<&str>)?;
    let menu = Menu::with_items(
        app,
        &[&open, &status_item, &active, &toggle, &settings, &quit],
    )?;
    let tray = TrayIconBuilder::new()
        .icon(app.default_window_icon().unwrap().clone())
        .tooltip("Ferry")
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
                show(tray.app_handle())
            }
        })
        .on_menu_event(|app, event| match event.id.as_ref() {
            "show" => show(app),
            "active" | "settings" => {
                show(app);
                let state = app.state::<Arc<AppState>>();
                let pending = state.jobs.lock().unwrap().iter().any(|j| {
                    let j = j.lock().unwrap();
                    j.received && j.phase == "pending"
                });
                let _ = app.emit(
                    "tray-nav",
                    if event.id.as_ref() == "settings" {
                        4
                    } else if pending {
                        1
                    } else {
                        2
                    },
                );
            }
            "receive" => {
                let s = app.state::<Arc<AppState>>();
                s.remote.disabled.fetch_xor(true, Ordering::Relaxed);
                s.remote.refresh.store(true, Ordering::Relaxed);
                *s.remote.pair.lock().unwrap() = Default::default();
            }
            "quit" => app.exit(0),
            _ => {}
        })
        .build(app)?;
    let state = app.state::<Arc<AppState>>().inner().clone();
    tauri::async_runtime::spawn(async move {
        let mut last = String::new();
        loop {
            let off = state.remote.off();
            let status = if off {
                "수신 꺼짐".into()
            } else {
                state.remote.listener.lock().unwrap().clone()
            };
            let current = state.jobs.lock().unwrap().iter().find_map(|job| {
                let j = job.lock().unwrap();
                if j.phase == "pending" && j.received {
                    Some("받은 요청 · 승인 대기".to_owned())
                } else if j.running() {
                    Some(format!("전송 진행 {}%", j.bytes * 100 / j.size.max(1)))
                } else {
                    None
                }
            });
            let text = format!(
                "Ferry · {status}{}",
                current
                    .as_ref()
                    .map(|v| format!(" · {v}"))
                    .unwrap_or_default()
            );
            if text != last {
                let _ = status_item.set_text(&status);
                let _ = active.set_text(current.as_deref().unwrap_or("전송 관리"));
                let _ = tray.set_tooltip(Some(&text));
                let _ = toggle.set_text(if off {
                    "수신 켜기"
                } else {
                    "수신 끄기"
                });
                last = text;
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
    });
    Ok(())
}
