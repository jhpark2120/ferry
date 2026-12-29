use crate::model::*;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tauri::{AppHandle, State};
use tauri_plugin_autostart::ManagerExt;
use tauri_plugin_notification::NotificationExt;
#[derive(Clone, Copy, Serialize, Deserialize, Debug, PartialEq)]
pub struct Preferences {
    #[serde(default)]
    pub limit: u16,
    #[serde(default)]
    pub resume: bool,
    pub send: u8,
    pub receive: u8,
    pub alerts: bool,
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            limit: 0,
            resume: false,
            send: 1,
            receive: 1,
            alerts: true,
        }
    }
}
impl Preferences {
    fn validate(self) -> R<Self> {
        if self.limit > 1024 {
            return Err("속도 범위 오류".into());
        }
        if !(1..=3).contains(&self.send) || !(1..=3).contains(&self.receive) {
            return Err("방향별 동시 전송은 1~3개입니다.".into());
        }
        Ok(self)
    }
}
pub fn load(book: &Book) -> R<Preferences> {
    use rusqlite::OptionalExtension;
    let db = book.db()?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS settings(id INTEGER PRIMARY KEY,data TEXT NOT NULL)",
    )
    .map_err(fail)?;
    let raw: Option<String> = db
        .query_row("SELECT data FROM settings WHERE id=1", [], |r| r.get(0))
        .optional()
        .map_err(fail)?;
    match raw {
        None => Ok(Default::default()),
        Some(v) => serde_json::from_str::<Preferences>(&v)
            .map_err(fail)?
            .validate(),
    }
}
#[tauri::command]
pub fn preferences(
    app: AppHandle,
    s: State<'_, Arc<AppState>>,
    options: Option<Preferences>,
    startup: Option<bool>,
    test: Option<bool>,
) -> R<serde_json::Value> {
    let auto = app.autolaunch();
    if let Some(on) = startup {
        if on { auto.enable() } else { auto.disable() }.map_err(fail)?;
    }
    if let Some(p) = options {
        p.validate()?;
        s.book
            .db()?
            .execute(
                "INSERT OR REPLACE INTO settings VALUES(1,?)",
                [serde_json::to_string(&p).map_err(fail)?],
            )
            .map_err(fail)?;
        *s.remote.preferences.lock().unwrap() = p;
    }
    if test == Some(true) {
        alert(&app, "알림 시험 · Ferry 알림을 확인하세요.")?
    }
    let p = *s.remote.preferences.lock().unwrap();
    Ok(serde_json::json!({"options":p,"startup":auto.is_enabled().map_err(fail)?}))
}
fn alert(app: &AppHandle, msg: &str) -> R<()> {
    app.notification()
        .builder()
        .title("Ferry")
        .body(msg)
        .show()
        .map_err(fail)
}
pub fn available(s: &AppState, list: &[Shared], received: bool) -> bool {
    let p = *s.remote.preferences.lock().unwrap();
    let used = list
        .iter()
        .filter(|x| {
            let j = x.lock().unwrap();
            j.received == received && j.running()
        })
        .count();
    used < (if received { p.receive } else { p.send }) as usize
}
pub fn admit(s: &AppState, list: &[Shared], j: &mut Job) -> R<()> {
    let mut waiting = 0;
    let mut pos = 0;
    for x in list {
        let t = x.lock().unwrap();
        pos = pos.max(t.position);
        if j.received == t.received && t.phase == "queued" {
            waiting += 1
        }
    }
    if waiting >= 64 {
        return Err("대기열이 가득 찼습니다.".into());
    }
    if waiting > 0 || !available(s, list, j.received) {
        j.phase = "queued".into();
        j.position = pos + 1;
        j.until = 0;
    }
    Ok(())
}
fn claim(s: &AppState, received: bool) -> R<Option<Shared>> {
    let list = s.jobs.lock().unwrap();
    if !available(s, &list, received) {
        return Ok(None);
    }
    let Some((_, job)) = list
        .iter()
        .filter_map(|x| {
            let j = x.lock().unwrap();
            (j.received == received && j.phase == "queued")
                .then_some(((!j.priority, j.position), x.clone()))
        })
        .min_by_key(|x| x.0)
    else {
        return Ok(None);
    };
    {
        let mut j = job.lock().unwrap();
        j.expire();
        if j.phase != "queued" {
            return Ok(None);
        }
        let mut next = j.clone();
        next.phase = if received { "pending" } else { "preparing" }.into();
        next.until = now() + 120;
        s.book.save(&next)?;
        *j = next;
    }
    Ok(Some(job))
}
fn events(s: &AppState, seen: &mut HashMap<String, String>) -> Vec<&'static str> {
    let mut out = vec![];
    for x in s.jobs.lock().unwrap().iter() {
        let j = x.lock().unwrap();
        if seen.get(&j.id) == Some(&j.phase) {
            continue;
        }
        seen.insert(j.id.clone(), j.phase.clone());
        match j.phase.as_str() {
            "pending" if j.received => {
                out.push("새 수신 요청이 있습니다. 받은 요청에서 확인하세요.")
            }
            "done" if j.received => out.push("받은 파일을 저장했습니다."),
            "done" => out.push("상대 PC에 파일을 저장했습니다."),
            "disconnected" => out.push("연결이 중단되었습니다. 전송 관리에서 확인하세요."),
            "error" => out.push("전송에 실패했습니다. 전송 기록을 확인하세요."),
            _ => {}
        }
    }
    out
}
pub(crate) fn due(s: &AppState) -> Option<Shared> {
    let list = s.jobs.lock().unwrap();
    let enabled = s.remote.preferences.lock().unwrap().resume;
    if enabled && !available(s, &list, false) {
        return None;
    }
    let net = s.remote.net.lock().unwrap().clone();
    for job in list.iter() {
        let mut j = job.lock().unwrap();
        if !enabled {
            j.retry_at = 0;
            continue;
        }
        if !j.received
            && j.phase == "disconnected"
            && j.retry_at != 0
            && j.retry_at <= now()
            && j.expires > now()
            && net.peers.iter().any(|d| d.id == j.peer_id && d.online)
        {
            j.retry_at = 0;
            j.attempts += 1;
            return Some(job.clone());
        }
    }
    None
}
pub fn start(app: AppHandle, s: Arc<AppState>) {
    let mut seen = HashMap::new();
    events(&s, &mut seen);
    tauri::async_runtime::spawn(async move {
        loop {
            if let Ok(Some(job)) = claim(&s, false) {
                tauri::async_runtime::spawn(crate::wire::launch_queued(s.clone(), job));
            }
            if !s.remote.off() {
                if let Ok(Some(j)) = claim(&s, true) {
                    let _ = crate::wire::automatic(&s, &j);
                }
            }
            if let Some(job) = due(&s) {
                tauri::async_runtime::spawn(crate::wire::retry(s.clone(), job));
            }
            let changes = events(&s, &mut seen);
            let enabled = s.remote.preferences.lock().unwrap().alerts;
            if enabled {
                for msg in changes {
                    let _ = alert(&app, msg);
                }
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    });
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{bundle::Plan, wire};
    use std::sync::Mutex;
    fn state(t: &tempfile::TempDir) -> Arc<AppState> {
        Arc::new(AppState {
            book: Book(t.path().join("test.db")),
            remote: Default::default(),
            jobs: Mutex::new(vec![]),
            selected: Mutex::new(Default::default()),
        })
    }
    fn add(s: &Arc<AppState>, recv: bool) -> Shared {
        let mut j = Job::new("private.txt".into(), 0, digest(&[]));
        j.received = recv;
        wire::insert(s, j, &Plan::default()).unwrap()
    }
    #[test]
    fn priority_and_fifo() {
        let t = tempfile::tempdir().unwrap();
        let s = state(&t);
        let first = add(&s, false);
        let a = add(&s, false);
        let b = add(&s, false);
        let urgent = add(&s, false);
        urgent.lock().unwrap().priority = true;
        assert!(claim(&s, false).unwrap().is_none());
        first.lock().unwrap().step("cancel").unwrap();
        for next in [urgent, a, b] {
            let dispatched = claim(&s, false).unwrap().unwrap();
            assert!(Arc::ptr_eq(&next, &dispatched));
            assert_eq!(next.lock().unwrap().phase, "preparing");
            next.lock().unwrap().step("cancel").unwrap();
        }
    }
    #[test]
    fn independent_limits_and_no_preemption() {
        let t = tempfile::tempdir().unwrap();
        let s = state(&t);
        let tx = add(&s, false);
        let rx = add(&s, true);
        let wait = add(&s, true);
        assert_eq!(tx.lock().unwrap().phase, "pending");
        assert_eq!(rx.lock().unwrap().phase, "pending");
        assert_eq!(wait.lock().unwrap().phase, "queued");
        assert_eq!(wait.lock().unwrap().until, 0);
        s.remote.preferences.lock().unwrap().receive = 3;
        claim(&s, true).unwrap().unwrap();
        let third = add(&s, true);
        let fourth = add(&s, true);
        assert_eq!(fourth.lock().unwrap().phase, "queued");
        s.remote.preferences.lock().unwrap().receive = 1;
        assert!(third.lock().unwrap().running());
        assert!(claim(&s, true).unwrap().is_none());
        for item in [rx, wait, third] {
            item.lock().unwrap().step("cancel").unwrap()
        }
        claim(&s, true).unwrap().unwrap();
        let mut j = fourth.lock().unwrap();
        assert!(j.until >= now() + 118);
        assert_eq!(j.bytes, 0);
        j.step("accept").unwrap();
    }
    #[test]
    fn restart_requires_release() {
        let t = tempfile::tempdir().unwrap();
        let s = state(&t);
        add(&s, false);
        add(&s, false);
        add(&s, true);
        add(&s, true);
        *s.jobs.lock().unwrap() = s.book.load().unwrap();
        assert!(claim(&s, false).unwrap().is_none());
        let jobs = s.jobs.lock().unwrap();
        let held = jobs
            .iter()
            .find(|x| x.lock().unwrap().phase == "held")
            .unwrap();
        assert!(!held.lock().unwrap().received);
        held.lock().unwrap().step("release").unwrap();
        drop(jobs);
        assert!(claim(&s, false).unwrap().is_some());
        assert!(claim(&s, true).unwrap().is_none());
    }
    #[test]
    fn preferences_and_private_events() {
        let t = tempfile::tempdir().unwrap();
        let s = state(&t);
        let mut p = load(&s.book).unwrap();
        assert_eq!(p, Preferences::default());
        p.send = 0;
        assert!(p.validate().is_err());
        p.send = 2;
        p.receive = 4;
        assert!(p.validate().is_err());
        p.receive = 3;
        p.alerts = false;
        s.book
            .db()
            .unwrap()
            .execute(
                "INSERT INTO settings VALUES(1,?)",
                [serde_json::to_string(&p).unwrap()],
            )
            .unwrap();
        assert_eq!(load(&s.book).unwrap(), p);
        let mut seen = HashMap::new();
        let rx = add(&s, true);
        add(&s, true);
        let msgs = events(&s, &mut seen);
        assert_eq!(msgs.len(), 1);
        assert!(!msgs[0].contains("private"));
        assert!(events(&s, &mut seen).is_empty());
        rx.lock().unwrap().phase = "done".into();
        assert_eq!(events(&s, &mut seen).len(), 1);
    }
}
