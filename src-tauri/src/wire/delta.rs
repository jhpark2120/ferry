use super::*;
use std::path::Path;

pub(super) struct Previous {
    data: Stream,
    path: String,
    identical: bool,
    size: u64,
}

// Only reuse bytes previously delivered by this pinned identity to this folder.
// Never answer a block query against an arbitrary local file.
fn previous(s: &State, d: &Device, j: &Job) -> R<Previous> {
    let (n, _) = lookup(s, &d.id)?;
    let cert = pin(s, &n, d)?;
    let history = s.jobs.lock().unwrap().clone();
    let old = history
        .iter()
        .find_map(|x| {
            let a = x.lock().unwrap();
            (a.received
                && a.phase == "done"
                && a.peer_id == d.id
                && a.name == j.name
                && Path::new(&a.path).parent() == Some(&j.checkpoint.root))
            .then(|| a.clone())
        })
        .ok_or("이전 기록 없음")?;
    let old_plan = s.book.plan(&old.id)?;
    if make_offer(&old, &old_plan, false).binding(&n, d, &cert)? != old.binding {
        return Err("이전 기기 변경".into());
    }
    let (pick, plan) = Plan::scan(vec![old.path.clone().into()])?;
    if pick.size != old.size || plan.entries != old_plan.entries {
        return Err("이전 목록 변경".into());
    }
    let data = plan.stream(old.size)?;
    if data.sha != old.hash {
        return Err("이전 파일 변경".into());
    }
    let identical =
        j.size == old.size && j.hash == old.hash && s.book.plan(&j.id)?.entries == plan.entries;
    Ok(Previous {
        data,
        path: old.path,
        identical,
        size: old.size,
    })
}

impl Session {
    pub(super) fn reuse(&mut self, s: &State, d: &Device, job: &Shared, body: &[u8]) -> R<String> {
        let j = job.lock().unwrap().clone();
        let (offset, hashes): (u64, String) = serde_json::from_slice(body).map_err(fail)?;
        let parts: Vec<_> = hashes.split(',').filter(|_| !hashes.is_empty()).collect();
        if offset != j.bytes
            || offset % CHUNK as u64 != 0
            || offset > j.size
            || parts.len() > 64
            || parts.len() as u64 > (j.size - offset).div_ceil(CHUNK as u64)
            || parts
                .iter()
                .any(|x| x.len() != 64 || !x.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err("블록 요청 오류".into());
        }
        let guards = lock_dir(&j.checkpoint.root)?;
        if let Some(key) = &j.checkpoint.folder_key {
            if crate::lab::file_key(guards.last().ok_or("폴더 없음")?)? != *key {
                return Err("폴더 변경".into());
            }
        }
        let Some(old) = self.previous.get_or_init(|| previous(s, d, &j).ok()) else {
            return Ok(r#"{"available":false}"#.into());
        };
        if old.identical && offset == 0 && self.sink.is_none() {
            let mut current = job.lock().unwrap();
            if current.phase != "sending" || s.remote.off() {
                return Err("수신 중단".into());
            }
            let mut done = current.clone();
            done.phase = "done".into();
            done.bytes = j.size;
            done.reused = j.size;
            done.path = old.path.clone();
            done.checkpoint = Default::default();
            s.book.save(&done)?;
            *current = done;
            s.selected.lock().unwrap().remove(&j.id);
            return Ok(serde_json::json!({"duplicate":true,"committed_bytes":j.size}).to_string());
        }
        let mut at = offset;
        let mut misses = 0;
        for expected in parts {
            let idx = at as usize / CHUNK;
            let len = (j.size - at).min(CHUNK as u64);
            if old.size.saturating_sub(at).min(CHUNK as u64) != len
                || old.data.hash_list(idx, 1).as_deref() != Ok(expected)
            {
                misses += 1;
                at += len;
                continue;
            }
            if misses > 0 || job.lock().unwrap().phase != "sending" {
                break;
            }
            let Ok(data) = old.data.read(at, len as usize) else {
                misses = 1;
                break;
            };
            if self.sink.is_none() {
                let root = s
                    .selected
                    .lock()
                    .unwrap()
                    .remove(&j.id)
                    .ok_or("저장 위치 없음")?;
                self.sink = Some(Sink::start(root, job.clone(), s.book.clone())?);
            }
            at = self.sink.as_mut().unwrap().put(idx, &data, expected)?;
            job.lock().unwrap().reused += len;
        }
        let committed = job.lock().unwrap().bytes;
        Ok(
            serde_json::json!({"available":true,"committed_bytes":committed,"misses":misses})
                .to_string(),
        )
    }
}
