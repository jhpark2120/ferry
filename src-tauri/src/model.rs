use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};
pub type R<T> = Result<T, String>;
pub const CHUNK: usize = 4194304;
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
pub fn fail(e: impl std::fmt::Display) -> String {
    e.to_string()
}
pub fn digest(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}
pub fn hash(file: &mut File) -> R<String> {
    file.seek(SeekFrom::Start(0)).map_err(fail)?;
    let mut sha = Sha256::new();
    let mut buf = vec![0; 1024 * 512];
    loop {
        let n = file.read(&mut buf).map_err(fail)?;
        if n == 0 {
            break;
        }
        sha.update(&buf[..n]);
    }
    file.rewind().map_err(fail)?;
    Ok(format!("{:x}", sha.finalize()))
}
pub fn valid(s: &str) -> bool {
    let stem = s.split('.').next().unwrap_or("").trim_end().to_uppercase();
    let reserved = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str())
        || ["COM", "LPT"].iter().any(|p| {
            stem.strip_prefix(p)
                .is_some_and(|t| t.chars().count() == 1 && "123456789¹²³".contains(t))
        });
    !s.is_empty()
        && !reserved
        && s.encode_utf16().count() <= 255
        && !s.ends_with([' ', '.'])
        && !s.contains(['\\', '/', ':', '<', '>', '|', '?', '*', '"'])
        && !s
            .chars()
            .any(|c| c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
}
pub fn volume_check(dir: &Path, required: Option<u64>) -> R<()> {
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::null_mut;
    use windows_sys::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetDriveTypeW, GetVolumeInformationW,
    };
    let root = dir.ancestors().last().ok_or("경로 오류")?;
    let path: Vec<u16> = root.as_os_str().encode_wide().chain([0]).collect();
    // The drive root passed to each Windows API is NUL-terminated; each writable
    // buffer is local and remains alive until the synchronous call returns.
    unsafe {
        if !matches!(GetDriveTypeW(path.as_ptr()), 2 | 3) {
            return Err("로컬 디스크를 선택하세요.".into());
        }
        let mut kind = [0u16; 32];
        if GetVolumeInformationW(
            path.as_ptr(),
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            null_mut(),
            kind.as_mut_ptr(),
            kind.len() as u32,
        ) == 0
            || String::from_utf16_lossy(&kind).trim_end_matches('\0') != "NTFS"
        {
            return Err("로컬 NTFS 폴더를 선택하세요.".into());
        }
        if let Some(n) = required {
            let mut free = 0;
            if GetDiskFreeSpaceExW(path.as_ptr(), &mut free, null_mut(), null_mut()) == 0
                || free < n.saturating_add(256 * 1024 * 1024)
            {
                return Err("저장 공간이 부족하거나 확인할 수 없습니다. 파일 크기 외에 256 MiB가 필요합니다.".into());
            }
        }
    }
    Ok(())
}
pub fn lock_dir(dir: &Path) -> R<Vec<File>> {
    if !dir.is_absolute()
        || !matches!(dir.components().next(),Some(std::path::Component::Prefix(p)) if matches!(p.kind(),std::path::Prefix::Disk(_)))
        || dir
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err("로컬 드라이브의 일반 폴더를 선택하세요.".into());
    }
    volume_check(dir, None)?;
    let mut handles = vec![];
    for p in dir.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let f = OpenOptions::new()
            .read(true)
            .share_mode(3)
            .custom_flags(0x02200000)
            .open(p)
            .map_err(fail)?;
        let m = f.metadata().map_err(fail)?;
        if !m.is_dir() || m.file_attributes() & 0x400 != 0 {
            return Err("연결된 폴더는 사용할 수 없습니다.".into());
        }
        handles.push(f)
    }
    Ok(handles)
}
pub fn open_source(p: &Path) -> R<File> {
    let _locks = lock_dir(p.parent().ok_or("경로 오류")?)?;
    let f = OpenOptions::new()
        .read(true)
        .share_mode(1)
        .custom_flags(0x08200000)
        .open(p)
        .map_err(fail)?;
    let m = f.metadata().map_err(fail)?;
    if !m.is_file() || m.file_attributes() & 0x400 != 0 || m.len() > 1 << 40 {
        return Err("1 TiB 이하의 일반 파일을 선택하세요.".into());
    }
    Ok(f)
}
#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct Job {
    #[serde(default)]
    pub reused: u64,
    #[serde(default)]
    pub saved: u64,
    #[serde(skip)]
    pub retry_at: u64,
    #[serde(skip)]
    pub attempts: u8,
    pub id: String,
    pub name: String,
    pub peer: String,
    #[serde(default)]
    pub peer_id: String,
    #[serde(default)]
    pub batch_bytes: usize,
    #[serde(default)]
    pub ack_ms: u64,
    #[serde(default)]
    pub commit_ms: Option<u64>,
    pub received: bool,
    pub size: u64,
    pub bytes: u64,
    pub phase: String,
    pub until: u64,
    pub hash: String,
    pub path: String,
    pub history: Vec<f64>,
    #[serde(default)]
    pub expires: u64,
    #[serde(default)]
    pub priority: bool,
    #[serde(default)]
    pub position: u64,
    #[serde(default)]
    pub files: usize,
    #[serde(default)]
    pub folders: usize,
    #[serde(default)]
    pub binding: String,
    #[serde(default)]
    pub checkpoint: Checkpoint,
}
#[derive(Clone, Default, Debug, Serialize, Deserialize)]
pub struct Checkpoint {
    #[serde(default)]
    pub folder_key: Option<String>,
    #[serde(default)]
    pub tree: Vec<(String, String, bool)>,
    pub root: PathBuf,
    pub part: String,
    pub key: String,
    pub prefix: String,
}
pub type Shared = Arc<Mutex<Job>>;
impl Job {
    pub fn new(name: String, size: u64, hash: String) -> Self {
        Self {
            reused: 0,
            saved: 0,
            retry_at: 0,
            attempts: 0,
            id: uuid::Uuid::new_v4().to_string(),
            name,
            size,
            hash,
            phase: "pending".into(),
            peer: String::new(),
            peer_id: String::new(),
            batch_bytes: 0,
            ack_ms: 0,
            commit_ms: None,
            received: true,
            bytes: 0,
            until: now() + 120,
            path: String::new(),
            history: vec![],
            priority: false,
            position: 0,
            expires: now() + 7 * 86400,
            files: 1,
            folders: 0,
            binding: String::new(),
            checkpoint: Default::default(),
        }
    }
    // Limit handles and checkpoint metadata per transfer.
    pub fn direct_tree(&self) -> bool {
        self.folders > 0 && self.files + self.folders <= 256
    }
    pub fn expire(&mut self) {
        if matches!(self.phase.as_str(), "disconnected" | "queued" | "held")
            && self.expires <= now()
        {
            self.phase = "expired".into();
            self.path.clear();
        }
        if self.phase == "pending" && self.until <= now() {
            self.phase = "expired".into()
        }
    }
    pub fn step(&mut self, act: &str) -> R<()> {
        self.expire();
        self.phase = match (self.phase.as_str(), act) {
            ("held", "release") => "queued",
            ("pending", "reject") => "declined",
            ("pending", "accept") => "sending",
            ("sending", "pause") => "paused",
            ("paused", "resume") => "sending",
            (
                "queued" | "held" | "preparing" | "pending" | "sending" | "paused" | "checking"
                | "disconnected" | "reconnecting",
                "cancel",
            ) => "cancelled",
            _ => return Err("이미 상태가 바뀐 작업입니다.".into()),
        }
        .into();
        Ok(())
    }
    pub fn running(&self) -> bool {
        matches!(
            self.phase.as_str(),
            "preparing"
                | "pending"
                | "sending"
                | "paused"
                | "checking"
                | "committing"
                | "reconnecting"
        )
    }
}
#[derive(Clone)]
pub struct Book(pub PathBuf);
impl Book {
    pub fn db(&self) -> R<Connection> {
        let c = Connection::open(&self.0).map_err(fail)?;
        c.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; CREATE TABLE IF NOT EXISTS log(id TEXT PRIMARY KEY, stamp INTEGER NOT NULL, data TEXT NOT NULL); CREATE TABLE IF NOT EXISTS plans(id TEXT PRIMARY KEY,data TEXT NOT NULL);").map_err(fail)?;
        Ok(c)
    }
    pub fn save(&self, j: &Job) -> R<()> {
        Self::save_on(&self.db()?, j)
    }
    pub fn save_on(db: &Connection, j: &Job) -> R<()> {
        db.execute("INSERT INTO log VALUES(?1,?2,?3) ON CONFLICT(id) DO UPDATE SET data=excluded.data, stamp=excluded.stamp",params![j.id,now(),serde_json::to_string(j).map_err(fail)?]).map_err(fail)?;
        Ok(())
    }
    pub fn plan(&self, id: &str) -> R<crate::bundle::Plan> {
        let json: String = self
            .db()?
            .query_row("SELECT data FROM plans WHERE id=?", [id], |row| row.get(0))
            .map_err(fail)?;
        serde_json::from_str(&json).map_err(fail)
    }
    pub fn record(&self, id: &str, p: &crate::bundle::Plan) -> R<()> {
        self.db()?
            .execute(
                "INSERT INTO plans VALUES(?,?)",
                params![id, serde_json::to_string(p).map_err(fail)?],
            )
            .map_err(fail)?;
        Ok(())
    }
    pub fn load(&self) -> R<Vec<Shared>> {
        let db = self.db()?;
        {
            let mut stmt = db
                .prepare("SELECT data FROM log WHERE stamp<?")
                .map_err(fail)?;
            for row in stmt
                .query_map([now().saturating_sub(30 * 86400)], |r| {
                    r.get::<_, String>(0)
                })
                .map_err(fail)?
            {
                let j: Job = serde_json::from_str(&row.map_err(fail)?).map_err(fail)?;
                if j.received && j.phase != "committing" && j.phase != "done" {
                    crate::lab::cleanup(&j.checkpoint)
                }
            }
        }
        db.execute(
            "DELETE FROM log WHERE stamp<?1",
            [now().saturating_sub(30 * 86400)],
        )
        .map_err(fail)?;
        db.execute("DELETE FROM plans WHERE id NOT IN (SELECT id FROM log)", [])
            .map_err(fail)?;
        let mut stmt = db
            .prepare("SELECT data FROM log ORDER BY stamp DESC,rowid DESC LIMIT 250")
            .map_err(fail)?;
        let mut result = vec![];
        for s in stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(fail)?
        {
            let mut j: Job = serde_json::from_str(&s.map_err(fail)?).map_err(fail)?;
            if matches!(j.phase.as_str(), "queued" | "preparing" | "held") {
                j.phase = if j.received || j.expires <= now() {
                    "expired"
                } else {
                    "held"
                }
                .into();
            } else if j.running() {
                if !j.binding.is_empty()
                    && j.phase != "pending"
                    && j.phase != "committing"
                    && (!j.received || !j.checkpoint.root.as_os_str().is_empty())
                {
                    j.phase = "disconnected".into();
                    j.path = "앱 종료로 전송이 중단되었습니다.".into();
                } else if j.phase == "pending" {
                    j.phase = "expired".into()
                } else {
                    j.phase = "error".into();
                    j.path = if j.path.is_empty() {
                        "전송이 중단되었습니다. 원본을 다시 선택하세요.".into()
                    } else {
                        format!("저장 결과를 확인하세요. {}", j.path)
                    }
                }
            }
            j.expire();
            if j.received && matches!(j.phase.as_str(), "expired" | "cancelled") {
                crate::lab::cleanup(&j.checkpoint);
            }
            result.push(Arc::new(Mutex::new(j)))
        }
        Ok(result)
    }
}
pub struct AppState {
    pub remote: crate::wire::Remote,
    pub book: Book,
    pub jobs: Mutex<Vec<Shared>>,
    pub selected: Mutex<HashMap<String, PathBuf>>,
}
#[cfg(test)]
mod tests {
    #[test]
    fn disk_space() {
        let d = tempfile::tempdir().unwrap();
        assert!(volume_check(d.path(), Some(u64::MAX)).is_err());
        assert!(volume_check(d.path(), Some(1)).is_ok());
    }
    use super::*;
    #[test]
    fn names() {
        for bad in [
            "",
            "..",
            "../hi",
            r"C:\x",
            r"\\host\name",
            "COM1.txt",
            "nul.txt",
            "a:b",
            "file ",
            "end.",
            "a\u{202e}abc",
            "AUX",
            "Lpt¹.foo",
        ] {
            assert!(!valid(bad), "{bad}")
        }
        assert!(valid("제주 여행 🌊.zip"))
    }
    #[test]
    fn expiry() {
        let mut j = Job::new("a".into(), 0, "".into());
        j.until = now();
        assert!(j.step("accept").is_err());
        assert_eq!(j.phase, "expired")
    }
    #[test]
    fn approval() {
        let mut j = Job::new("a".into(), 0, "".into());
        assert!(j.step("resume").is_err());
        j.step("reject").unwrap();
        assert!(j.step("accept").is_err());
        assert_eq!(j.bytes, 0)
    }
    #[test]
    fn state() {
        let mut j = Job::new("a".into(), 0, "".into());
        for action in ["accept", "pause", "resume", "cancel"] {
            j.step(action).unwrap()
        }
        assert!(j.step("resume").is_err())
    }
    #[test]
    fn restart() {
        let d = tempfile::tempdir().unwrap();
        let b = Book(d.path().join("test.db"));
        let mut j = Job::new("hi".into(), 11, "".into());
        b.save(&j).unwrap();
        assert_eq!(b.load().unwrap()[0].lock().unwrap().phase, "expired");
        j.phase = "committing".into();
        b.save(&j).unwrap();
        assert_eq!(b.load().unwrap()[0].lock().unwrap().phase, "error")
    }
}
