use crate::{
    bundle::{Manifest, Pick, Plan},
    model::*,
    tailscale, tray, wire,
};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tauri::{AppHandle, Manager, State};
use tauri_plugin_dialog::DialogExt;
#[derive(Default)]
struct Explorer(Mutex<Option<Vec<PathBuf>>>);
struct Dropped(Mutex<Option<Vec<PathBuf>>>);
#[derive(Default)]
struct Selection(Mutex<Option<(Pick, Plan)>>);
#[tauri::command]
fn network(s: State<'_, Arc<AppState>>) -> tailscale::Net {
    s.remote
        .refresh
        .store(true, std::sync::atomic::Ordering::Relaxed);
    s.remote.net.lock().unwrap().clone()
}
#[tauri::command]
fn panel(explorer: State<'_, Explorer>, s: State<'_, Arc<AppState>>) -> R<serde_json::Value> {
    let mut net = s.remote.net.lock().unwrap().clone();
    let mut pins = vec![];
    for device in &mut net.peers {
        if let Some(cert) = s.book.pin(&net.scope, &device.id)? {
            device.ready = device.online;
            let fingerprint = digest(&cert);
            let rule = crate::comfort::rule(&s.book, &net.scope, &device.id, &fingerprint)?;
            pins.push(
                serde_json::json!({"name":device.name,"id":device.id,"fingerprint":fingerprint,"folder":rule.as_ref().map(|r|&r.0),"auto":rule.as_ref().is_some_and(|r|r.2)}),
            );
        }
    }
    let mut pair = s.remote.pair.lock().unwrap();
    if !pair.mode.is_empty() && pair.until <= now() {
        *pair = wire::Pair {
            note: "페어링 시간 만료".into(),
            ..Default::default()
        }
    }
    Ok(
        serde_json::json!({"watch":s.remote.watch.lock().unwrap().clone(),"explorer":explorer.0.lock().unwrap().is_some(),"net":net,"pair":pair.clone(),"pins":pins,"listener":s.remote.listener.lock().unwrap().clone(),"off":s.remote.off()}),
    )
}
#[tauri::command]
fn pairing(s: State<'_, Arc<AppState>>, id: String, action: String) -> R<()> {
    match action.as_str() {
        "listen" | "dial" => wire::begin(s.inner().clone(), id, action == "listen"),
        "disable" | "enable" => {
            s.remote
                .disabled
                .store(action == "disable", std::sync::atomic::Ordering::Relaxed);
            s.remote
                .refresh
                .store(true, std::sync::atomic::Ordering::Relaxed);
            *s.remote.pair.lock().unwrap() = Default::default();
            Ok(())
        }
        "forget" => {
            let (n, d) = wire::lookup(&s, &id)?;
            wire::revoke(s.inner(), &n, &d)
        }
        _ => {
            let mut p = s.remote.pair.lock().unwrap();
            if p.token != id {
                return Err("요청이 변경되었습니다.".into());
            }
            if action == "confirm" && p.mode == "compare" && !p.code.is_empty() && p.until > now() {
                p.mode = "confirmed".into()
            } else {
                *p = Default::default()
            }
            Ok(())
        }
    }
}
#[tauri::command]
fn jobs(s: State<'_, Arc<AppState>>) -> R<Vec<Job>> {
    let mut out = vec![];
    for job in s.jobs.lock().unwrap().iter() {
        let mut j = job.lock().unwrap();
        let was = matches!(
            j.phase.as_str(),
            "pending" | "disconnected" | "queued" | "held"
        );
        j.expire();
        if was && j.phase == "expired" {
            if j.received {
                crate::lab::cleanup(&j.checkpoint)
            }
            s.selected.lock().unwrap().remove(&j.id);
            s.book.save(&j)?
        }
        let mut visible = j.clone();
        visible.checkpoint = Default::default();
        visible.binding.clear();
        out.push(visible)
    }
    Ok(out)
}
#[tauri::command]
async fn prepare(
    app: AppHandle,
    drop_event: bool,
    folder: bool,
    source: Option<String>,
) -> R<Option<Pick>> {
    let paths = if source.as_deref() == Some("clipboard") {
        Some(crate::comfort::clipboard(&app)?)
    } else if source.as_deref() == Some("explorer") {
        app.state::<Explorer>().0.lock().unwrap().take()
    } else if drop_event {
        app.state::<Dropped>().0.lock().unwrap().take()
    } else if folder {
        app.dialog()
            .file()
            .blocking_pick_folder()
            .map(|p| p.into_path().map(|p| vec![p]).map_err(fail))
            .transpose()?
    } else {
        app.dialog()
            .file()
            .blocking_pick_files()
            .map(|v| {
                v.into_iter()
                    .map(|p| p.into_path().map_err(fail))
                    .collect::<R<Vec<_>>>()
            })
            .transpose()?
    };
    let Some(paths) = paths else { return Ok(None) };
    let (pick, plan) = tauri::async_runtime::spawn_blocking(move || Plan::scan(paths))
        .await
        .map_err(fail)??;
    *app.state::<Selection>().0.lock().unwrap() = Some((pick.clone(), plan));
    Ok(Some(pick))
}
#[tauri::command]
fn manifest(s: State<'_, Arc<AppState>>, id: String) -> R<Manifest> {
    Ok(s.book.plan(&id)?.entries)
}
#[tauri::command]
async fn propose(
    token: String,
    peer: String,
    s: State<'_, Arc<AppState>>,
    selection: State<'_, Selection>,
) -> R<String> {
    let (n, d) = wire::lookup(&s, &peer)?;
    if !d.online || s.book.pin(&n.scope, &peer)?.is_none() {
        return Err("온라인 상태와 페어링을 확인하세요.".into());
    }
    let (pick, plan) = selection
        .0
        .lock()
        .unwrap()
        .as_ref()
        .filter(|(p, _)| p.token == token)
        .cloned()
        .ok_or("다시 선택하세요.")?;
    let size = pick.size;
    let (data, plan) =
        tauri::async_runtime::spawn_blocking(move || plan.stream(size).map(|data| (data, plan)))
            .await
            .map_err(fail)??;
    let mut j = Job::new(pick.name, size, data.sha.clone());
    j.files = pick.files;
    j.folders = pick.folders;
    let id = j.id.clone();
    let job = wire::outgoing(&s, &n, &d, j, plan)?;
    selection.0.lock().unwrap().take();
    let immediate = job.lock().unwrap().position == 0;
    if immediate {
        tauri::async_runtime::spawn(wire::send(s.inner().clone(), n, d, data, job));
    }
    Ok(id)
}
#[tauri::command]
async fn control(
    app: AppHandle,
    id: String,
    action: String,
    s: State<'_, Arc<AppState>>,
) -> R<bool> {
    let shared = s
        .jobs
        .lock()
        .unwrap()
        .iter()
        .find(|j| j.lock().unwrap().id == id)
        .cloned()
        .ok_or("요청이 없습니다.")?;
    if action == "priority" {
        let mut j = shared.lock().unwrap();
        if j.phase != "queued" {
            return Err("대기 중인 항목만 변경할 수 있습니다.".into());
        }
        j.priority = !j.priority;
        s.book.save(&j)?;
        return Ok(true);
    }
    if action == "retry" {
        wire::retry(s.inner().clone(), shared).await?;
        return Ok(true);
    }
    if action != "accept" {
        let mut j = shared.lock().unwrap();
        let dormant = j.phase == "disconnected";
        j.step(&action)?;
        if dormant && j.received {
            crate::lab::cleanup(&j.checkpoint)
        }
        if !j.running() {
            s.selected.lock().unwrap().remove(&id);
        }
        s.book.save(&j)?;
        return Ok(true);
    }

    {
        {
            let mut j = shared.lock().unwrap();
            j.expire();
            if !j.received || j.phase != "pending" {
                return Err("유효한 요청이 아닙니다.".into());
            }
        }
        let peer = shared.lock().unwrap().peer_id.clone();
        let scope = s.remote.net.lock().unwrap().scope.clone();
        let mut picker = app.dialog().file();
        if let Some(pin) = s.book.pin(&scope, &peer)? {
            if let Some((dir, _, _)) = crate::comfort::rule(&s.book, &scope, &peer, &digest(&pin))?
            {
                if lock_dir(&dir).is_ok() {
                    picker = picker.set_directory(dir)
                }
            }
        }
        let Some(dest) = picker
            .set_title("복사본을 저장할 로컬 NTFS 폴더 선택")
            .blocking_pick_folder()
        else {
            return Ok(false);
        };
        let dest = dest.into_path().map_err(fail)?;
        crate::comfort::accept(&s, &shared, dest, None)?;
        Ok(true)
    }
}
#[tauri::command]
async fn diagnose(s: State<'_, Arc<AppState>>, id: String) -> R<serde_json::Value> {
    tokio::time::timeout(
        std::time::Duration::from_secs(60),
        wire::measure(s.inner().clone(), id),
    )
    .await
    .map_err(|_| "측정 시간 초과")?
}
#[tauri::command]
fn quit(app: AppHandle) {
    app.exit(0)
}
pub fn start() {
    tauri::Builder::default()
        .manage(Explorer(Mutex::new(crate::comfort::args(
            std::env::args().collect(),
        ))))
        .plugin(tauri_plugin_single_instance::init(|app, args, _| {
            if let Some(paths) = crate::comfort::args(args) {
                *app.state::<Explorer>().0.lock().unwrap() = Some(paths);
            }
            tray::show(app)
        }))
        .plugin(tauri_plugin_autostart::Builder::new().arg("--tray").build())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let dir = app.path().app_local_data_dir()?;
            std::fs::create_dir_all(&dir)?;
            let book = Book(dir.join("transfers.db"));
            crate::comfort::init(&book).map_err(std::io::Error::other)?;
            crate::comfort::purge(&dir);
            let jobs = book.load().map_err(std::io::Error::other)?;
            book.setup_identity().map_err(std::io::Error::other)?;
            let state = Arc::new(AppState {
                remote: Default::default(),
                book,
                jobs: Mutex::new(jobs),
                selected: Mutex::new(HashMap::new()),
            });
            *state.remote.preferences.lock().unwrap() =
                crate::queue::load(&state.book).map_err(std::io::Error::other)?;
            app.manage(state.clone());
            tray::install(app)?;
            if std::env::args().any(|a| a == "--tray") {
                if let Some(w) = app.get_webview_window("main") {
                    w.hide()?;
                }
            }
            crate::queue::start(app.handle().clone(), state.clone());
            app.manage(Selection::default());
            tauri::async_runtime::spawn(wire::monitor(state));
            app.manage(Dropped(Mutex::new(None)));
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::DragDrop(tauri::DragDropEvent::Drop { paths, .. }) = event {
                *window.state::<Dropped>().0.lock().unwrap() = Some(paths.clone());
            }
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if window.hide().is_ok() {
                    api.prevent_close()
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            crate::smart::watch,
            crate::comfort::destination,
            crate::comfort::explorer,
            network,
            panel,
            pairing,
            jobs,
            prepare,
            propose,
            control,
            manifest,
            diagnose,
            quit,
            crate::queue::preferences
        ])
        .run(tauri::generate_context!())
        .expect("Ferry 앱을 시작할 수 없습니다.");
}
