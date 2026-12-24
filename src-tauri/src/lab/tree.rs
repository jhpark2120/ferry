//! A bounded set of open NTFS handles represents one ordered byte stream.
//! Files stay inside a private staging directory until the final digest matches.
use super::file_key;
use crate::{bundle::Entry, model::*};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, Write},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

pub(super) struct Tree {
    files: Vec<(File, u64, u64)>,
    dirs: Vec<(PathBuf, File)>,
}
fn directory(p: &Path) -> R<File> {
    lock_dir(p)?.pop().ok_or_else(|| "폴더 오류".into())
}
fn matches_key(f: &File, key: &str) -> bool {
    file_key(f).is_ok_and(|k| k == key)
}
pub(super) fn cleanup(c: &Checkpoint) {
    let root = c.root.join(&c.part);
    let Ok(handle) = directory(&root) else { return };
    if !matches_key(&handle, &c.key) {
        return;
    }
    for (name, key, dir) in c.tree.iter().rev() {
        if !name.split('/').all(valid) {
            continue;
        }
        let p = root.join(name);
        let Ok(_g) = lock_dir(p.parent().unwrap()) else {
            continue;
        };
        if *dir {
            if directory(&p).is_ok_and(|f| matches_key(&f, key)) {
                let _ = fs::remove_dir(&p);
            }
        } else if open_source(&p).is_ok_and(|f| matches_key(&f, key)) {
            let _ = fs::remove_file(&p);
        }
    }
    drop(handle);
    let _ = fs::remove_dir(root);
}
impl Tree {
    pub(super) fn open(path: &Path, c: &mut Checkpoint, list: &[Entry], fresh: bool) -> R<Self> {
        if fresh {
            fs::create_dir(path).map_err(fail)?
        }
        let h = directory(path)?;
        if fresh {
            c.key = file_key(&h)?
        } else if !matches_key(&h, &c.key) || c.tree.len() != list.len() {
            return Err("임시 폴더가 바뀌었습니다.".into());
        }
        let mut tree = Self {
            files: vec![],
            dirs: vec![(path.into(), h)],
        };
        let mut start = 0;
        for (i, e) in list.iter().enumerate() {
            let p = path.join(&e.path);
            let _guards = lock_dir(p.parent().ok_or("경로 오류")?)?;
            let f = if e.dir {
                if fresh {
                    fs::create_dir(&p).map_err(fail)?
                }
                directory(&p)?
            } else {
                OpenOptions::new()
                    .create_new(fresh)
                    .read(true)
                    .write(true)
                    .share_mode(1)
                    .custom_flags(0x08200000)
                    .open(&p)
                    .map_err(fail)?
            };
            let key = file_key(&f)?;
            if fresh {
                c.tree.push((e.path.clone(), key, e.dir))
            } else if c.tree[i] != (e.path.clone(), key, e.dir) {
                return Err("임시 항목이 교체되었습니다.".into());
            }
            if e.dir {
                tree.dirs.push((p, f))
            } else {
                tree.files.push((f, start, e.size));
                start += e.size;
            }
        }
        tree.check_count()?;
        Ok(tree)
    }
    fn check_count(&self) -> R<()> {
        let mut count = 1;
        for (dir, _) in &self.dirs {
            for child in fs::read_dir(dir).map_err(fail)? {
                child.map_err(fail)?;
                count += 1;
            }
        }
        if count != self.files.len() + self.dirs.len() {
            return Err("임시 폴더의 항목이 바뀌었습니다.".into());
        }
        Ok(())
    }
    pub(super) fn verify(&mut self, size: u64, job: &Shared, complete: bool) -> R<Sha256> {
        self.check_count()?;
        let mut sha = Sha256::new();
        let mut buf = vec![0; 1024 * 1024];
        for (f, start, n) in &mut self.files {
            let expected = size.saturating_sub(*start).min(*n);
            let actual = f.metadata().map_err(fail)?.len();
            if actual < expected || actual > *n || (complete && actual != *n) {
                return Err("임시 파일 크기가 달라졌습니다.".into());
            }
            if actual != expected {
                f.set_len(expected).map_err(fail)?
            }
            f.rewind().map_err(fail)?;
            let mut left = expected;
            while left > 0 {
                if job.lock().unwrap().phase == "cancelled" {
                    return Err("전송 취소".into());
                }
                let k = buf.len().min(left as usize);
                f.read_exact(&mut buf[..k]).map_err(fail)?;
                sha.update(&buf[..k]);
                left -= k as u64;
            }
        }
        Ok(sha)
    }
    pub(super) fn put(&mut self, at: u64, mut data: &[u8]) -> R<()> {
        let i = self.files.partition_point(|(_, start, n)| start + n <= at);
        let mut pos = at;
        for (f, start, n) in &mut self.files[i..] {
            if data.is_empty() {
                break;
            }
            let offset = pos - *start;
            let take = data.len().min((*n - offset) as usize);
            if take == 0 {
                continue;
            }
            f.seek(std::io::SeekFrom::Start(offset)).map_err(fail)?;
            f.write_all(&data[..take]).map_err(fail)?;
            f.sync_data().map_err(fail)?;
            pos += take as u64;
            data = &data[take..];
        }
        if !data.is_empty() {
            return Err("목록 크기 초과".into());
        }
        Ok(())
    }
}
