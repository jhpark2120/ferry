//! Ordered file stream, bounded manifest and NTFS directory publication.
use crate::model::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom},
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt},
    path::{Path, PathBuf},
};
use unicode_normalization::UnicodeNormalization;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub path: String,
    pub size: u64,
    pub dir: bool,
}
pub type Manifest = Option<Vec<Entry>>;
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Plan {
    pub peer: String,
    pub entries: Manifest,
    sources: Vec<(PathBuf, u64)>,
}
#[derive(Clone, Serialize)]
pub struct Pick {
    pub name: String,
    pub size: u64,
    pub token: String,
    pub files: usize,
    pub folders: usize,
    pub entries: Manifest,
}
pub fn validate(entries: &Manifest, total: u64) -> R<(usize, usize)> {
    if total > 1 << 40 {
        return Err("전체 용량은 1 TiB까지 지원합니다.".into());
    }
    let Some(list) = entries else {
        return Ok((1, 0));
    };
    if list.len() > 10000 || serde_json::to_vec(list).map_err(fail)?.len() > CHUNK - 4096 {
        return Err("목록이 너무 큽니다. 나누어 보내세요.".into());
    }
    let mut names = HashMap::new();
    let (mut files, mut sum) = (0, 0u64);
    for e in list {
        if e.path.split('/').count() > 32
            || !e.path.split('/').all(valid)
            || e.path.encode_utf16().count() > 4096
            || (e.dir && e.size != 0)
        {
            return Err("허용되지 않는 상대 경로입니다.".into());
        }
        let key = |p: &str| p.nfc().collect::<String>().to_uppercase();
        if let Some((parent, _)) = e.path.rsplit_once('/') {
            if names.get(&key(parent)) != Some(&(parent, true)) {
                return Err("상위 폴더 정보가 없습니다.".into());
            }
        }
        if names
            .insert(key(&e.path), (e.path.as_str(), e.dir))
            .is_some()
        {
            return Err(format!("중복 이름입니다. {}", e.path));
        }
        if !e.dir {
            files += 1
        }
        sum = sum.checked_add(e.size).ok_or("크기 오류")?;
    }
    if sum != total {
        return Err("목록과 전체 크기가 다릅니다.".into());
    }
    Ok((files, 1 + list.len() - files))
}
fn label(p: &Path) -> R<String> {
    p.file_name()
        .and_then(|n| n.to_str())
        .filter(|n| valid(n))
        .map(String::from)
        .ok_or("허용되지 않는 이름입니다.".into())
}
impl Plan {
    pub fn scan(paths: Vec<PathBuf>) -> R<(Pick, Self)> {
        if paths.is_empty() || paths.len() > 10000 {
            return Err("최대 10,000개까지 선택하세요.".into());
        }
        let single = paths.len() == 1;
        let name = if single {
            label(&paths[0])?
        } else {
            "Ferry 파일 모음".into()
        };
        let mut plan = Self::default();
        let mut list = vec![];
        let mut stack = Vec::new();
        for path in paths.into_iter().rev() {
            stack.push((path.clone(), label(&path)?, single))
        }
        while let Some((p, rel, root)) = stack.pop() {
            if rel.split('/').count() > 32 || list.len() >= 10000 {
                return Err("폴더 깊이 또는 항목 수 제한을 초과했습니다.".into());
            }
            let _lock = lock_dir(p.parent().ok_or("드라이브 전체는 선택할 수 없습니다.")?)?;
            if fs::symlink_metadata(&p).map_err(fail)?.is_dir() {
                let _guard = lock_dir(&p)?;
                if !root {
                    list.push(Entry {
                        path: rel.clone(),
                        size: 0,
                        dir: true,
                    })
                }
                for child in fs::read_dir(&p).map_err(fail)? {
                    let path = child.map_err(fail)?.path();
                    let name = label(&path)?;
                    if stack.len() + list.len() >= 10000 {
                        return Err("최대 10,000개까지 지원합니다.".into());
                    }
                    stack.push((
                        path,
                        if root { name } else { format!("{rel}/{name}") },
                        false,
                    ));
                }
            } else {
                let size = open_source(&p)?.metadata().map_err(fail)?.len();
                plan.sources.push((p, size));
                if root {
                    return Ok((
                        Pick {
                            name,
                            size,
                            token: uuid::Uuid::new_v4().to_string(),
                            files: 1,
                            folders: 0,
                            entries: None,
                        },
                        plan,
                    ));
                }
                list.push(Entry {
                    path: rel,
                    size,
                    dir: false,
                })
            }
        }
        let size = plan.sources.iter().map(|x| x.1).sum();
        plan.entries = Some(list);
        let (files, folders) = validate(&plan.entries, size)?;
        Ok((
            Pick {
                name,
                size,
                token: uuid::Uuid::new_v4().to_string(),
                files,
                folders,
                entries: plan.entries.clone(),
            },
            plan,
        ))
    }
    pub fn incoming(peer: String, entries: Manifest) -> Self {
        Self {
            peer,
            entries,
            ..Default::default()
        }
    }
    pub fn stream(&self, total: u64) -> R<Stream> {
        let mut starts = vec![];
        let mut size = 0;
        for (p, n) in &self.sources {
            if open_source(p)?.metadata().map_err(fail)?.len() != *n {
                return Err("원본 크기가 변경되었습니다.".into());
            }
            if *n != 0 {
                starts.push((size, p.clone(), *n))
            }
            size += n;
        }
        if size != total {
            return Err("원본을 확인하세요.".into());
        }
        let mut data = Stream {
            compress: false,
            starts,
            reader: Default::default(),
            pool: Default::default(),
            hashes: vec![],
            sha: String::new(),
        };
        // Bound read-ahead while the ordered whole-file digest runs on another core.
        let (send, recv) = std::sync::mpsc::sync_channel::<bytes::Bytes>(1);
        data.sha = std::thread::scope(|scope| -> R<String> {
            let worker = std::thread::Builder::new()
                .spawn_scoped(scope, move || {
                    let mut sha = Sha256::new();
                    for part in recv {
                        sha.update(&part)
                    }
                    format!("{:x}", sha.finalize())
                })
                .map_err(fail)?;
            for off in (0..size).step_by(CHUNK) {
                let chunk = data.read(off, (size - off).min(CHUNK as u64) as usize)?;
                if off == 0 && chunk.len() >= 1024 {
                    let sample = &chunk[..chunk.len().min(32768)];
                    data.compress = crate::smart::pack(sample).is_some();
                }
                send.send(chunk.clone()).map_err(fail)?;
                data.hashes.push(Sha256::digest(&chunk).into());
            }
            drop(send);
            worker.join().map_err(|_| "해시 계산 오류".into())
        })?;
        Ok(data)
    }
}
type Pool = std::sync::Arc<std::sync::Mutex<Vec<Vec<u8>>>>;
struct Buffer(Vec<u8>, Pool);
impl AsRef<[u8]> for Buffer {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}
impl Drop for Buffer {
    fn drop(&mut self) {
        if let Ok(mut p) = self.1.lock() {
            if p.len() < 3 {
                p.push(std::mem::take(&mut self.0))
            }
        }
    }
}
pub struct Stream {
    pub compress: bool,
    reader: std::sync::Mutex<Option<(u64, File, u64)>>,
    pool: Pool,
    starts: Vec<(u64, PathBuf, u64)>,
    hashes: Vec<[u8; 32]>,
    pub sha: String,
}
impl Stream {
    pub fn hash_list(&self, index: usize, count: usize) -> R<String> {
        use std::fmt::Write;
        let part = self
            .hashes
            .get(index..index.checked_add(count).ok_or("범위 오류")?)
            .ok_or("해시 목록 오류")?;
        let mut out = String::with_capacity(count * 65);
        for hash in part {
            if !out.is_empty() {
                out.push(',')
            }
            for byte in hash {
                write!(&mut out, "{byte:02x}").unwrap()
            }
        }
        Ok(out)
    }
    pub fn read(&self, offset: u64, len: usize) -> R<bytes::Bytes> {
        let mut out = self.pool.lock().unwrap().pop().unwrap_or_default();
        out.resize(len, 0);
        let mut reader = self.reader.lock().unwrap();
        let mut at = offset;
        let mut pos = 0;
        let index = self
            .starts
            .partition_point(|(start, _, n)| start + n <= offset);
        for (start, p, size) in &self.starts[index..] {
            if reader.as_ref().is_none_or(|(base, _, _)| base != start) {
                *reader = Some((*start, open_source(p)?, 0))
            }
            let (_, f, cursor) = reader.as_mut().unwrap();
            if f.metadata().map_err(fail)?.len() != *size {
                return Err("원본이 변경되었습니다.".into());
            }
            let within = at - start;
            if within != *cursor {
                f.seek(SeekFrom::Start(within)).map_err(fail)?;
            }
            let n = (len - pos).min((size - within) as usize);
            f.read_exact(&mut out[pos..pos + n]).map_err(fail)?;
            *cursor = within + n as u64;
            if *cursor == *size {
                reader.take();
            }
            pos += n;
            at += n as u64;
            if pos == len {
                break;
            }
        }
        drop(reader);
        if pos != len
            || self
                .hashes
                .get(offset as usize / CHUNK)
                .is_some_and(|h| Sha256::digest(&out)[..] != h[..])
        {
            return Err("원본 내용이 변경되었습니다. 다시 선택하세요.".into());
        }
        Ok(bytes::Bytes::from_owner(Buffer(out, self.pool.clone())))
    }
}
pub struct Stage {
    path: PathBuf,
    files: Vec<PathBuf>,
    dirs: Vec<PathBuf>,
    guards: Vec<File>,
    published: bool,
}
impl Drop for Stage {
    fn drop(&mut self) {
        self.guards.clear();
        if !self.published {
            for p in self.files.iter().rev() {
                if let Ok(_g) = lock_dir(p.parent().unwrap()) {
                    let _ = fs::remove_file(p);
                }
            }
            for p in self.dirs.iter().rev() {
                if let Ok(_g) = lock_dir(p.parent().unwrap()) {
                    let _ = fs::remove_dir(p);
                }
            }
        }
    }
}
impl Stage {
    pub fn verified_tree(path: PathBuf) -> Self {
        // Direct-tree cleanup belongs to the checkpoint owner, including on failure.
        Self {
            path,
            files: vec![],
            dirs: vec![],
            guards: vec![],
            published: true,
        }
    }
    pub fn extract(root: &Path, src: &mut File, list: &[Entry], job: &Shared) -> R<Self> {
        let path = root.join(format!(".ferry-{}.stage", uuid::Uuid::new_v4()));
        fs::create_dir(&path).map_err(fail)?;
        let mut stage = Self {
            path: path.clone(),
            dirs: vec![path.clone()],
            files: vec![],
            guards: lock_dir(&path)?,
            published: false,
        };
        src.rewind().map_err(fail)?;
        let mut sha = Sha256::new();
        let mut buf = vec![0; 1024 * 1024];
        for e in list {
            if job.lock().unwrap().phase != "checking" {
                return Err("저장이 취소되었습니다.".into());
            }
            let dest = path.join(&e.path);
            let _g = lock_dir(dest.parent().ok_or("경로 오류")?)?;
            if e.dir {
                fs::create_dir(&dest).map_err(fail)?;
                stage.dirs.push(dest);
            } else {
                let mut out = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .share_mode(0)
                    .open(&dest)
                    .map_err(fail)?;
                stage.files.push(dest);
                let mut remaining = e.size;
                while remaining > 0 {
                    if job.lock().unwrap().phase != "checking" {
                        return Err("저장이 취소되었습니다.".into());
                    }
                    let n = buf.len().min(remaining as usize);
                    src.read_exact(&mut buf[..n]).map_err(fail)?;
                    std::io::Write::write_all(&mut out, &buf[..n]).map_err(fail)?;
                    sha.update(&buf[..n]);
                    remaining -= n as u64;
                }
                out.sync_all().map_err(fail)?;
            }
        }
        if format!("{:x}", sha.finalize()) != job.lock().unwrap().hash {
            return Err("묶음 검증 실패".into());
        }
        Ok(stage)
    }
    pub fn publish(&mut self, dest: &Path) -> std::io::Result<()> {
        use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
        let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
        let (from, to) = (wide(&self.path), wide(dest));
        self.guards.clear();
        // Both buffers live through the call. Zero flags prohibit overwriting.
        if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        self.published = true;
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::lab::Sink;
    use std::sync::{Arc, Mutex};
    #[test]
    fn manifest_rejections() {
        let file = |s: &str| Entry {
            path: s.to_string(),
            dir: false,
            size: 1,
        };
        for x in [
            "../a",
            "/absolute",
            "D:/drive",
            "a\\x",
            "missing/x",
            "NUL",
            "file:ads",
            "file.",
        ] {
            assert!(validate(&Some(vec![file(x)]), 1).is_err())
        }
        for (a, b) in [("Test", "test"), ("é", "e\u{301}")] {
            assert!(validate(&Some(vec![file(a), file(b)]), 2).is_err())
        }
        assert!(validate(&Some(vec![file("one")]), 2).is_err());
        assert!(validate(&Some(vec![file("one"); 10001]), 10001).is_err());
    }
    #[test]
    fn many_roots_collision_and_changes() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let f = root.join("a.bin");
        let g = root.join("폴더");
        fs::create_dir(&g).unwrap();
        fs::write(&f, b"abc").unwrap();
        fs::write(g.join("b"), b"xyz").unwrap();
        let (pick, plan) = Plan::scan(vec![f.clone(), g]).unwrap();
        let stream = plan.stream(6).unwrap();
        let data = stream.read(0, 6).unwrap();
        assert_eq!(&data[..], b"abcxyz");
        fs::write(f, b"bad").unwrap();
        assert!(stream.read(0, 6).is_err());
        let b = Book(root.join("test.db"));
        let mut j = Job::new(pick.name, 6, stream.sha);
        j.files = pick.files;
        j.folders = pick.folders;
        fs::create_dir(root.join(&j.name)).unwrap();
        b.record(&j.id, &plan).unwrap();
        j.step("accept").unwrap();
        let job = Arc::new(Mutex::new(j));
        let mut sink = Sink::start(root.into(), job, b).unwrap();
        sink.put(0, &data, &digest(&data)).unwrap();
        sink.finish().unwrap();
        assert!(root
            .join("Ferry 파일 모음")
            .read_dir()
            .unwrap()
            .next()
            .is_none());
        let saved = root.join("Ferry 파일 모음 (1)");
        assert_eq!(fs::read(saved.join("a.bin")).unwrap(), b"abc");
        assert_eq!(fs::read(saved.join("폴더/b")).unwrap(), b"xyz");
    }
    #[test]
    fn checkpoint_corruption_and_substitution() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let b = Book(root.join("t.db"));
        let mut j = Job::new("test".into(), 3, digest(b"abc"));
        j.binding = "bound".into();
        j.step("accept").unwrap();
        let job = Arc::new(Mutex::new(j));
        let mut sink = Sink::start(root.into(), job.clone(), b.clone()).unwrap();
        sink.put(0, b"abc", &digest(b"abc")).unwrap();
        drop(sink);
        let restored = b.load().unwrap()[0].clone();
        assert_eq!(restored.lock().unwrap().phase, "disconnected");
        let part = root.join(&restored.lock().unwrap().checkpoint.part);
        fs::write(&part, b"xyz").unwrap();
        restored.lock().unwrap().phase = "reconnecting".into();
        let sink = Sink::start(root.into(), restored.clone(), b.clone()).unwrap();
        assert_eq!(restored.lock().unwrap().bytes, 0);
        drop(sink);
        fs::rename(&part, root.join("moved")).unwrap();
        fs::write(&part, b"other").unwrap();
        assert!(Sink::start(root.into(), restored.clone(), b).is_err());
        crate::lab::cleanup(&restored.lock().unwrap().checkpoint);
        assert_eq!(fs::read(&part).unwrap(), b"other");
    }
    #[test]
    #[ignore]
    fn gibibyte_restart() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let b = Book(root.join("t.db"));
        let buf = vec![83; CHUNK];
        let sha = digest(&buf);
        let mut full = Sha256::new();
        for _ in 0..256 {
            full.update(&buf)
        }
        let mut j = Job::new(
            "large.bin".into(),
            1 << 30,
            format!("{:x}", full.finalize()),
        );
        j.binding = "bound".into();
        j.step("accept").unwrap();
        let mut sink = Sink::start(root.into(), Arc::new(Mutex::new(j)), b.clone()).unwrap();
        for i in 0..128 {
            sink.put(i, &buf, &sha).unwrap();
        }
        drop(sink);
        let job = b.load().unwrap()[0].clone();
        job.lock().unwrap().phase = "reconnecting".into();
        let mut sink = Sink::start(root.into(), job.clone(), b).unwrap();
        assert_eq!(job.lock().unwrap().bytes, 1 << 29);
        for i in 128..256 {
            sink.put(i, &buf, &sha).unwrap();
        }
        sink.finish().unwrap();
        assert_eq!(fs::metadata(root.join("large.bin")).unwrap().len(), 1 << 30);
    }
}
