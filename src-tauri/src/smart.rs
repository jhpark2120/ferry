use crate::{bundle::Plan, model::*, wire};
use flate2::{bufread::ZlibDecoder, write::ZlibEncoder, Compression};
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tauri::{AppHandle, State};
use tauri_plugin_dialog::DialogExt;

pub fn pack(data: &[u8]) -> Option<Vec<u8>> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(data).ok()?;
    let encoded = encoder.finish().ok()?;
    (encoded.len() * 10 < data.len() * 9).then_some(encoded)
}
pub fn unpack(data: &[u8]) -> R<Vec<u8>> {
    let mut decoder = ZlibDecoder::new(data);
    let mut out = Vec::new();
    decoder
        .by_ref()
        .take(CHUNK as u64 + 1)
        .read_to_end(&mut out)
        .map_err(fail)?;
    if out.len() > CHUNK || out.is_empty() || decoder.total_in() != data.len() as u64 {
        return Err("압축 블록 오류".into());
    }
    Ok(out)
}

#[derive(Clone, serde::Serialize)]
pub struct Watch {
    pub peer: String,
    pub name: String,
    pub root: PathBuf,
    pub note: String,
    pub active: bool,
    #[serde(skip)]
    scope: String,
    #[serde(skip)]
    cert: String,
    #[serde(skip)]
    key: String,
    #[serde(skip)]
    generation: String,
}
fn key(root: &Path) -> R<String> {
    crate::lab::file_key(lock_dir(root)?.last().ok_or("폴더 없음")?)
}
fn under(path: &Path, root: &Path) -> bool {
    path.ancestors().any(|p| {
        p.as_os_str().to_string_lossy().to_uppercase()
            == root.as_os_str().to_string_lossy().to_uppercase()
    })
}
pub fn check_receive(s: &AppState, path: &Path) -> R<()> {
    if s.remote
        .watch
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|w| w.active && under(path, &w.root))
    {
        return Err("동기화 원본 밖에 저장하세요.".into());
    }
    Ok(())
}
#[tauri::command]
pub async fn watch(
    app: AppHandle,
    s: State<'_, Arc<AppState>>,
    action: String,
    id: String,
    cert: String,
) -> R<()> {
    if action == "stop" {
        s.remote.watch.lock().unwrap().take();
        return Ok(());
    }
    let (net, d) = wire::lookup(&s, &id)?;
    if digest(&s.book.pin(&net.scope, &id)?.ok_or("페어링 필요")?) != cert {
        return Err("등록 변경".into());
    }
    if action == "choose" {
        let Some(dir) = app
            .dialog()
            .file()
            .set_title("이 기기로 보낼 원본 폴더 선택")
            .blocking_pick_folder()
        else {
            return Ok(());
        };
        let root = dir.into_path().map_err(fail)?;
        let db = s.book.0.parent().ok_or("저장 위치 오류")?;
        if root.parent().is_none() || under(db, &root) || under(&root, db) {
            return Err("별도의 원본 폴더를 선택하세요.".into());
        }
        let key = key(&root)?;
        let mut slot = s.remote.watch.lock().unwrap();
        if slot.as_ref().is_some_and(|w| w.active) {
            return Err("기존 동기화를 먼저 중지하세요.".into());
        }
        *slot = Some(Watch {
            peer: id,
            name: d.name,
            root,
            key,
            scope: net.scope,
            cert,
            active: false,
            note: "시작 전".into(),
            generation: uuid::Uuid::new_v4().to_string(),
        });
        return Ok(());
    }
    let w = {
        let mut slot = s.remote.watch.lock().unwrap();
        let w = slot.as_mut().ok_or("폴더 선택 필요")?;
        if action != "start" || w.active || id != w.peer || net.scope != w.scope || cert != w.cert {
            return Err("동기화 대상 확인 필요".into());
        }
        w.active = true;
        w.note = "첫 전송 준비 중".into();
        w.clone()
    };
    tauri::async_runtime::spawn(run(s.inner().clone(), w));
    Ok(())
}
impl Watch {
    fn update(&self, s: &AppState, note: &str) -> bool {
        let mut slot = s.remote.watch.lock().unwrap();
        let Some(w) = slot.as_mut().filter(|w| w.generation == self.generation) else {
            return false;
        };
        w.note = note.into();
        true
    }
    fn scan(&self, s: &Arc<AppState>, last: &mut String) -> R<Option<Shared>> {
        if key(&self.root)? != self.key {
            return Err("원본 폴더가 교체되었습니다.".into());
        }
        let (pick, plan) = Plan::scan(vec![self.root.clone()])?;
        let data = plan.stream(pick.size)?;
        let stamp = digest(&serde_json::to_vec(&(&plan.entries, &data.sha)).map_err(fail)?);
        if stamp == *last {
            return Ok(None);
        }
        let (n, d) = wire::lookup(s, &self.peer)?;
        if !d.online
            || n.scope != self.scope
            || digest(&s.book.pin(&n.scope, &self.peer)?.ok_or("등록 해제")?) != self.cert
            || key(&self.root)? != self.key
        {
            return Err("연결 또는 등록 변경".into());
        }
        let mut j = Job::new(pick.name, pick.size, data.sha.clone());
        j.files = pick.files;
        j.folders = pick.folders;
        if !self.update(s, "전송 대기 중") {
            return Ok(None);
        }
        let job = wire::outgoing(s, &n, &d, j, plan)?;
        *last = stamp;
        if job.lock().unwrap().position == 0 {
            tauri::async_runtime::spawn(wire::send(s.clone(), n, d, data, job.clone()));
        }
        Ok(Some(job))
    }
}
async fn run(s: Arc<AppState>, w: Watch) {
    let mut last = String::new();
    let mut current: Option<Shared> = None;
    let mut next = 0;
    loop {
        if !w.update(&s, "변경 확인 대기") {
            return;
        }
        if let Some(job) = &current {
            let phase = job.lock().unwrap().phase.clone();
            if phase == "done" {
                current = None;
                next = now() + 60;
            } else if matches!(
                phase.as_str(),
                "declined" | "error" | "expired" | "cancelled"
            ) {
                w.update(&s, "전송 중단 · 중지 후 다시 시작하세요");
                return;
            } else {
                w.update(
                    &s,
                    &format!("전송 관리에서 확인 · {}", job.lock().unwrap().name),
                );
            }
        }
        if current.is_none() && now() >= next {
            if wire::lookup(&s, &w.peer).is_ok_and(|(n, d)| d.online && n.scope == w.scope) {
                w.update(&s, "원본 변경 확인 중");
                let (watch, state, mut stamp) = (w.clone(), s.clone(), last.clone());
                match tokio::task::spawn_blocking(move || {
                    let result = watch.scan(&state, &mut stamp);
                    (result, stamp)
                })
                .await
                {
                    Ok((Ok(job), stamp)) => {
                        current = job;
                        last = stamp;
                        next = now() + 60;
                    }
                    Ok((Err(e), _)) => {
                        w.update(&s, &format!("중단 · {e}"));
                        return;
                    }
                    Err(_) => {
                        w.update(&s, "원본 확인 실패");
                        return;
                    }
                }
            } else {
                w.update(&s, "기기 연결 대기");
            }
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}
#[cfg(test)]
pub async fn exercise_watch(s: &Arc<AppState>, root: PathBuf) {
    let n = s.remote.net.lock().unwrap().clone();
    let peer = n.peers[0].id.clone();
    let cert = digest(&s.book.pin(&n.scope, &peer).unwrap().unwrap());
    let w = Watch {
        key: key(&root).unwrap(),
        peer,
        name: "PC".into(),
        root: root.clone(),
        scope: n.scope,
        cert,
        active: true,
        note: String::new(),
        generation: "test".into(),
    };
    *s.remote.watch.lock().unwrap() = Some(w.clone());
    let mut stamp = String::new();
    for phase in 0..2 {
        let mut data = vec![53; CHUNK + 1];
        data[CHUNK] = phase;
        std::fs::write(root.join("data.bin"), data).unwrap();
        let job = w.scan(s, &mut stamp).unwrap().unwrap();
        tokio::time::timeout(Duration::from_secs(30), async {
            while job.lock().unwrap().running() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap();
        let j = job.lock().unwrap().clone();
        assert_eq!(j.phase, "done", "{}", j.path);
        assert_eq!(j.reused, phase as u64 * CHUNK as u64);
        assert!(w.scan(s, &mut stamp).unwrap().is_none());
    }
    s.remote.watch.lock().unwrap().take();
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compression_limits() {
        let src = vec![5; CHUNK];
        let compressed = pack(&src).unwrap();
        assert_eq!(unpack(&compressed).unwrap(), src);
        assert!(unpack(&pack(&vec![0; CHUNK + 1]).unwrap()).is_err());
        assert!(unpack(&[1, 2, 3]).is_err());
    }
    #[test]
    fn folder_changes() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("source");
        std::fs::create_dir(&dir).unwrap();
        let s = Arc::new(AppState {
            book: Book(t.path().join("test.db")),
            remote: Default::default(),
            jobs: Default::default(),
            selected: Default::default(),
        });
        let w = Watch {
            peer: "p".into(),
            name: "test".into(),
            root: dir.clone(),
            key: key(&dir).unwrap(),
            note: String::new(),
            active: true,
            scope: "s".into(),
            cert: String::new(),
            generation: String::new(),
        };
        *s.remote.watch.lock().unwrap() = Some(w.clone());
        assert!(check_receive(&s, &dir.join("child")).is_err());
        let (_, p) = Plan::scan(vec![dir.clone()]).unwrap();
        let mut stamp = digest(&serde_json::to_vec(&(&p.entries, digest(b""))).unwrap());
        assert!(w.scan(&s, &mut stamp).unwrap().is_none());
        std::fs::write(dir.join("added"), "new").unwrap();
        assert!(w.scan(&s, &mut stamp).is_err()); // changed content requires an online peer
    }
}
