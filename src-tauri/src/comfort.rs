use crate::model::*;
use rusqlite::OptionalExtension;
use std::{
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    sync::Arc,
};
use tauri::{AppHandle, Manager, State};
use tauri_plugin_dialog::DialogExt;

pub fn init(book: &Book) -> R<()> {
    book.db()?.execute_batch("CREATE TABLE IF NOT EXISTS destinations(scope TEXT,peer TEXT,cert TEXT,path TEXT,folder TEXT,auto INTEGER,PRIMARY KEY(scope,peer))").map_err(fail)
}
pub fn rule(book: &Book, scope: &str, id: &str, cert: &str) -> R<Option<(PathBuf, String, bool)>> {
    book.db()?
        .query_row(
            "SELECT path,folder,auto FROM destinations WHERE scope=? AND peer=? AND cert=?",
            [scope, id, cert],
            |r| Ok((PathBuf::from(r.get::<_, String>(0)?), r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(fail)
}
pub fn clear(book: &Book, scope: &str, id: &str) -> R<()> {
    init(book)?;
    book.db()?
        .execute(
            "DELETE FROM destinations WHERE scope=? AND peer=?",
            [scope, id],
        )
        .map_err(fail)?;
    Ok(())
}
fn folder_key(path: &Path) -> R<String> {
    let handles = lock_dir(path)?;
    crate::lab::file_key(handles.last().ok_or("폴더 확인 실패")?)
}
#[tauri::command]
pub async fn destination(
    app: AppHandle,
    s: State<'_, Arc<AppState>>,
    id: String,
    cert: String,
    action: String,
) -> R<()> {
    let scope = s.remote.net.lock().unwrap().scope.clone();
    let check = || -> R<()> {
        if digest(&s.book.pin(&scope, &id)?.ok_or("페어링 필요")?) != cert {
            return Err("등록 정보 변경".into());
        }
        Ok(())
    };
    check()?;
    if action == "clear" {
        return clear(&s.book, &scope, &id);
    }
    let (path, key, auto) = if action == "choose" {
        let Some(p) = app
            .dialog()
            .file()
            .set_title("이 기기의 수신 전용 폴더 선택")
            .blocking_pick_folder()
        else {
            return Ok(());
        };
        let path = p.into_path().map_err(fail)?;
        let key = folder_key(&path)?;
        (path, key, false)
    } else {
        let (path, key, _) = rule(&s.book, &scope, &id, &cert)?.ok_or("먼저 폴더를 선택하세요.")?;
        if action == "on" && (path.parent().is_none() || folder_key(&path)? != key) {
            return Err("전용 폴더를 다시 지정하세요.".into());
        }
        (path, key, action == "on")
    };
    check()?;
    s.book
        .db()?
        .execute(
            "INSERT OR REPLACE INTO destinations VALUES(?,?,?,?,?,?)",
            rusqlite::params![
                scope,
                id,
                cert,
                path.to_str().ok_or("경로 오류")?,
                key,
                auto
            ],
        )
        .map_err(fail)?;
    Ok(())
}
pub fn accept(s: &AppState, job: &Shared, dest: PathBuf, key: Option<String>) -> R<()> {
    crate::smart::check_receive(s, &dest)?;
    let guards = lock_dir(&dest)?;
    if let Some(k) = &key {
        if crate::lab::file_key(guards.last().ok_or("폴더 오류")?)? != *k {
            return Err("저장 폴더 변경".into());
        }
    }
    let mut j = job.lock().unwrap();
    if !j.received || s.remote.off() {
        return Err("수신 불가".into());
    }
    let mut next = j.clone();
    next.step("accept")?;
    volume_check(
        &dest,
        Some(
            j.size
                * if j.folders > 0 && !j.direct_tree() {
                    2
                } else {
                    1
                },
        ),
    )?;
    next.checkpoint.root = dest.clone();
    next.checkpoint.folder_key = key;
    s.book.save(&next)?;
    s.selected.lock().unwrap().insert(j.id.clone(), dest);
    *j = next;
    Ok(())
}

// Static scripts only. Paths travel through environment variables, never script interpolation.
fn shell(script: &str, path: &Path) -> R<String> {
    let exe = PathBuf::from(std::env::var_os("SystemRoot").ok_or("Windows 경로 오류")?)
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let out=std::process::Command::new(exe).creation_flags(0x08000000).env("FERRY_PATH",path).args(["-NoProfile","-NonInteractive","-STA","-Command",&format!("$ErrorActionPreference='Stop';[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false);{script}")]).output().map_err(fail)?;
    if !out.status.success() {
        return Err("Windows 작업 실패 · 권한과 클립보드 내용을 확인하세요.".into());
    }
    String::from_utf8(out.stdout).map_err(fail)
}
#[tauri::command]
pub async fn explorer(enabled: Option<bool>) -> R<bool> {
    let action = match enabled {
        Some(true) => "install",
        Some(false) => "remove",
        None => "status",
    };
    let result = shell(
        &format!(
            r#"
$p=Join-Path ([Environment]::GetFolderPath('SendTo')) 'Ferry.lnk'
$w=New-Object -ComObject WScript.Shell
$l=$w.CreateShortcut($p)
if ((Test-Path -LiteralPath $p) -and $l.Description -ne 'Ferry SendTo'){{throw 'conflict'}}
switch ('{action}') {{
'install' {{$l.TargetPath=$env:FERRY_PATH;$l.Arguments='--send-to';$l.Description='Ferry SendTo';$l.Save()}}
'remove' {{if(Test-Path -LiteralPath $p){{Remove-Item -LiteralPath $p}}}}
}}
(Test-Path -LiteralPath $p) -and ($l.TargetPath -eq $env:FERRY_PATH)
"#
        ),
        &std::env::current_exe().map_err(fail)?,
    )?;
    Ok(result.trim() == "True")
}
pub fn clipboard(app: &AppHandle) -> R<Vec<PathBuf>> {
    let dir = app
        .path()
        .app_local_data_dir()
        .map_err(fail)?
        .join("Clipboard");
    std::fs::create_dir_all(&dir).map_err(fail)?;
    let _guards = lock_dir(&dir)?;
    let base = dir.join(format!("Ferry-{}", uuid::Uuid::new_v4()));
    let out = shell(
        r#"
Add-Type -AssemblyName System.Windows.Forms
$c=[Windows.Forms.Clipboard]
if($c::ContainsFileDropList()){$items=@($c::GetFileDropList())}
elseif($c::ContainsImage()){$p=$env:FERRY_PATH+'.png';$img=$c::GetImage();$img.Save($p,[Drawing.Imaging.ImageFormat]::Png);$items=@($p)}
elseif($c::ContainsText()){$p=$env:FERRY_PATH+'.txt';[IO.File]::WriteAllText($p,$c::GetText());$items=@($p)}
else{exit 0}
ConvertTo-Json -InputObject $items -Compress
"#,
        &base,
    )?;
    let paths: Vec<PathBuf> =
        serde_json::from_str(&out).map_err(|_| "복사한 파일, 이미지 또는 텍스트가 없습니다.")?;
    if paths.iter().any(|p| !local(p)) {
        return Err("로컬 파일만 선택하세요.".into());
    }
    Ok(paths)
}
fn local(p: &Path) -> bool {
    p.is_absolute()
        && matches!(p.components().next(),Some(std::path::Component::Prefix(x)) if matches!(x.kind(),std::path::Prefix::Disk(_)))
}
pub fn args(args: Vec<String>) -> Option<Vec<PathBuf>> {
    if args.get(1)?.as_str() != "--send-to" {
        return None;
    }
    let paths: Vec<_> = args.into_iter().skip(2).map(PathBuf::from).collect();
    (!paths.is_empty() && paths.iter().all(|p| local(p))).then_some(paths)
}
pub fn purge(dir: &Path) {
    let dir = dir.join("Clipboard");
    let Ok(_guards) = lock_dir(&dir) else { return };
    let Ok(files) = std::fs::read_dir(dir) else {
        return;
    };
    for f in files.flatten() {
        let p = f.path();
        if matches!(p.extension().and_then(|x| x.to_str()), Some("png" | "txt"))
            && p.file_stem()
                .and_then(|x| x.to_str())
                .and_then(|x| x.strip_prefix("Ferry-"))
                .is_some_and(|x| uuid::Uuid::parse_str(x).is_ok())
            && f.metadata().is_ok_and(|m| {
                m.is_file()
                    && m.modified()
                        .ok()
                        .and_then(|t| t.elapsed().ok())
                        .is_some_and(|t| t.as_secs() > 86400)
            })
        {
            let _ = std::fs::remove_file(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explorer_inputs() {
        assert!(args(vec!["Ferry".into(), "--tray".into()]).is_none());
        assert!(args(vec![
            "Ferry".into(),
            "--send-to".into(),
            r"\\server\x".into()
        ])
        .is_none());
        assert_eq!(
            args(vec![
                "Ferry".into(),
                "--send-to".into(),
                r"C:\한 글.txt".into(),
                r"D:\pics".into()
            ])
            .unwrap()
            .len(),
            2
        );
    }
    #[test]
    fn scoped_folder() {
        let t = tempfile::tempdir().unwrap();
        let b = Book(t.path().join("test.db"));
        init(&b).unwrap();
        let key = folder_key(t.path()).unwrap();
        b.db()
            .unwrap()
            .execute(
                "INSERT INTO destinations VALUES('net','pc','cert',?,?,1)",
                [t.path().to_str().unwrap(), &key],
            )
            .unwrap();
        assert!(rule(&b, "net", "pc", "other").unwrap().is_none());
        assert!(rule(&b, "other", "pc", "cert").unwrap().is_none());
        assert!(rule(&b, "net", "pc", "cert").unwrap().unwrap().2);
        clear(&b, "net", "pc").unwrap();
        assert!(rule(&b, "net", "pc", "cert").unwrap().is_none());
    }
    #[test]
    fn legacy_and_pacing() {
        let p: crate::queue::Preferences =
            serde_json::from_str(r#"{"send":2,"receive":1,"alerts":true}"#).unwrap();
        assert_eq!(p.limit, 0);
        assert!(!p.resume);
        let r = crate::wire::Remote::default();
        assert!(crate::wire::reserve(&r, 1, 65536).as_millis() >= 62);
        assert!(crate::wire::reserve(&r, 1, 65536).as_millis() >= 100);
    }
}
