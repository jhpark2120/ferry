//! Shared checkpointed receiver. The loopback harness only compiles in tests.
use crate::{bundle::Stage, model::*};
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::Request;
#[cfg(test)]
use hyper::{body::Incoming, service::service_fn, Response};
#[cfg(test)]
use hyper_util::rt::TokioIo;
#[cfg(test)]
use rustls::{
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    server::WebPkiClientVerifier,
    ClientConfig, RootCertStore, ServerConfig,
};
use sha2::{Digest, Sha256};
#[cfg(test)]
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
    time::Duration,
};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Seek, Write},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::Instant,
};
#[cfg(test)]
use tokio::net::{TcpListener, TcpStream};
#[cfg(test)]
use tokio_rustls::{TlsAcceptor, TlsConnector};
#[cfg(test)]
type Body = Full<Bytes>;
pub const MAX_BATCH: usize = 8;

// The producer reads at most one verified chunk ahead of the HTTP writer.
pub enum Upload {
    Single(Full<Bytes>),
    Pipeline(tokio::sync::mpsc::Receiver<std::io::Result<Bytes>>),
}
impl hyper::body::Body for Upload {
    type Data = Bytes;
    type Error = std::io::Error;
    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<hyper::body::Frame<Bytes>, Self::Error>>> {
        match &mut *self {
            Self::Single(b) => std::pin::Pin::new(b)
                .poll_frame(cx)
                .map(|r| r.map(|x| x.map_err(|never| match never {}))),
            Self::Pipeline(rx) => rx
                .poll_recv(cx)
                .map(|r| r.map(|item| item.map(hyper::body::Frame::data))),
        }
    }
    fn is_end_stream(&self) -> bool {
        matches!(self,Self::Single(b) if b.is_end_stream())
    }
}
type Client = hyper::client::conn::http1::SendRequest<Upload>;
pub async fn upload(
    tx: &mut Client,
    url: &str,
    source: std::sync::Arc<crate::bundle::Stream>,
    offset: u64,
    len: usize,
    pipeline: bool,
    compress: bool,
    state: std::sync::Arc<AppState>,
) -> R<serde_json::Value> {
    let count = len.div_ceil(CHUNK);
    let hashes = source.hash_list(offset as usize / CHUNK, count)?;
    let encoded = if compress && count == 1 {
        let src = source.clone();
        tokio::task::spawn_blocking(move || -> R<_> {
            let raw = src.read(offset, len)?;
            Ok(crate::smart::pack(&raw).map(Bytes::from))
        })
        .await
        .map_err(fail)??
    } else {
        None
    };
    let wire_len = encoded.as_ref().map_or(len, Bytes::len);
    let (push, rx) = tokio::sync::mpsc::channel(1);
    let task = tokio::task::spawn_blocking(move || {
        for pos in (0..len).step_by(CHUNK) {
            if push.is_closed() {
                break;
            }
            let data = if let Some(buf) = &encoded {
                Ok(buf.clone())
            } else {
                source.read(offset + pos as u64, (len - pos).min(CHUNK))
            };
            if let Ok(buf) = &data {
                if state.remote.preferences.lock().unwrap().limit > 0 {
                    for start in (0..buf.len()).step_by(65536) {
                        let end = (start + 65536).min(buf.len());
                        let rate = state.remote.preferences.lock().unwrap().limit;
                        if rate > 0 {
                            let wait = crate::wire::reserve(&state.remote, rate, end - start);
                            std::thread::sleep(wait);
                        }
                        if push.blocking_send(Ok(buf.slice(start..end))).is_err() {
                            return;
                        }
                    }
                    continue;
                }
            }
            let failed = data.is_err();
            if push
                .blocking_send(data.map_err(std::io::Error::other))
                .is_err()
                || failed
            {
                break;
            }
        }
    });
    let mut req = Request::put(url);
    if wire_len < len {
        req = req.header("X-Ferry-Zlib", "1")
    } else if pipeline {
        req = req.header("X-Ferry-Pipeline", "1")
    }
    let req = req
        .header("Host", "localhost")
        .header("Content-Length", wire_len)
        .header("X-Chunk-SHA256", hashes)
        .body(Upload::Pipeline(rx))
        .map_err(fail)?;
    let mut reply = exchange(tx, req).await?;
    if let Some(map) = reply.as_object_mut() {
        map.insert("saved".into(), (len - wire_len).into());
    }
    task.await.map_err(fail)?;
    Ok(reply)
}
#[cfg(test)]
fn cert() -> R<(CertificateDer<'static>, PrivateKeyDer<'static>)> {
    let c = rcgen::generate_simple_self_signed(vec!["localhost".into()]).map_err(fail)?;
    Ok((
        c.cert.der().clone(),
        PrivatePkcs8KeyDer::from(c.key_pair.serialize_der()).into(),
    ))
}
#[cfg(test)]
fn configs(wrong: bool) -> R<(TlsAcceptor, TlsConnector)> {
    let (a, ak) = cert()?;
    let (b, bk) = cert()?;
    let mut a_roots = RootCertStore::empty();
    a_roots
        .add(if wrong { cert()?.0 } else { b.clone() })
        .map_err(fail)?;
    let mut b_roots = RootCertStore::empty();
    b_roots.add(a.clone()).map_err(fail)?;
    // This provider is confined to the loopback test binary. Review provider
    // selection independently for the eventual network-enabled release.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let client_auth =
        WebPkiClientVerifier::builder_with_provider(Arc::new(b_roots), provider.clone())
            .build()
            .map_err(fail)?;
    let versions = &[&rustls::version::TLS13];
    let mut server = ServerConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(versions)
        .map_err(fail)?
        .with_client_cert_verifier(client_auth)
        .with_single_cert(vec![b], bk)
        .map_err(fail)?;
    let mut client = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(versions)
        .map_err(fail)?
        .with_root_certificates(a_roots)
        .with_client_auth_cert(vec![a], ak)
        .map_err(fail)?;
    server.alpn_protocols = vec![b"filetransfer/1".to_vec()];
    client.alpn_protocols = server.alpn_protocols.clone();
    client.resumption = rustls::client::Resumption::disabled();
    Ok((
        TlsAcceptor::from(Arc::new(server)),
        TlsConnector::from(Arc::new(client)),
    ))
}
#[cfg(test)]
async fn pair(
    wrong: bool,
) -> R<(
    tokio_rustls::server::TlsStream<TcpStream>,
    tokio_rustls::client::TlsStream<TcpStream>,
)> {
    let (server, client) = configs(wrong)?;
    let listener = TcpListener::bind("127.0.0.1:0").await.map_err(fail)?;
    let sender = TcpStream::connect(listener.local_addr().map_err(fail)?)
        .await
        .map_err(fail)?;
    let (receiver, remote) = listener.accept().await.map_err(fail)?;
    drop(listener);
    if remote != sender.local_addr().map_err(fail)? {
        return Err("잘못된 로컬 연결".into());
    }
    let (s, c) = tokio::try_join!(
        server.accept(receiver),
        client.connect("localhost".try_into().unwrap(), sender)
    )
    .map_err(fail)?;
    let label = b"EXPORTER-Channel-Binding";
    let sc = s
        .get_ref()
        .1
        .export_keying_material([0u8; 32], label, Some(&[]))
        .map_err(fail)?;
    let cc = c
        .get_ref()
        .1
        .export_keying_material([0u8; 32], label, Some(&[]))
        .map_err(fail)?;
    if sc != cc {
        return Err("채널 확인 실패".into());
    }
    Ok((s, c))
}
mod tree;
pub struct Sink {
    progress: rusqlite::Connection,
    tree: Option<tree::Tree>,
    file: Option<File>,
    temp: PathBuf,
    root: PathBuf,
    _guards: Vec<File>,
    job: Shared,
    book: Book,
    prefix: Sha256,
    chunk: usize,
    last: Option<String>,
    samples: Vec<(Instant, u64)>,
}
pub fn file_key(f: &File) -> R<String> {
    use std::os::windows::{fs::MetadataExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // The borrowed file and writable output remain live throughout this call.
    if unsafe { GetFileInformationByHandle(f.as_raw_handle(), &mut info) } == 0
        || info.nNumberOfLinks != 1
        || f.metadata().map_err(fail)?.file_attributes() & 0x400 != 0
    {
        return Err("임시 파일의 소유 정보를 확인할 수 없습니다.".into());
    }
    Ok(format!(
        "{}-{}-{}",
        info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow
    ))
}
pub fn cleanup(c: &Checkpoint) {
    if c.part.is_empty() || !valid(&c.part) || !c.part.starts_with(".ferry-") {
        return;
    }
    let Ok(_g) = lock_dir(&c.root) else { return };
    let p = c.root.join(&c.part);
    if c.part.ends_with(".stage") {
        tree::cleanup(c);
        return;
    }
    if let Ok(f) = open_source(&p) {
        if file_key(&f).as_ref() == Ok(&c.key) {
            drop(f);
            let _ = std::fs::remove_file(p);
        }
    }
}
impl Drop for Sink {
    fn drop(&mut self) {
        drop(self.file.take());
        drop(self.tree.take());
        let j = self.job.lock().unwrap();
        if j.binding.is_empty()
            || matches!(
                j.phase.as_str(),
                "done" | "cancelled" | "declined" | "expired"
            )
        {
            if j.checkpoint.part.ends_with(".stage") {
                cleanup(&j.checkpoint)
            } else {
                let _ = std::fs::remove_file(&self.temp);
            }
        }
    }
}
impl Sink {
    pub fn start(root: PathBuf, job: Shared, book: Book) -> R<Self> {
        let j = job.lock().unwrap().clone();
        if !matches!(j.phase.as_str(), "sending" | "paused" | "reconnecting") || !valid(&j.name) {
            return Err("수신 승인이 필요합니다.".into());
        }
        let guards = lock_dir(&root)?;
        let mut c = j.checkpoint.clone();
        if let Some(key) = &c.folder_key {
            if file_key(guards.last().ok_or("폴더 없음")?)? != *key {
                return Err("수신 폴더 변경".into());
            }
        }
        let fresh = c.part.is_empty();
        if fresh {
            c.root = root.clone();
            c.part = format!(
                ".ferry-{}.{}",
                uuid::Uuid::new_v4(),
                if j.direct_tree() { "stage" } else { "part" }
            );
        } else if root != c.root || !valid(&c.part) || !c.part.starts_with(".ferry-") {
            return Err("임시 경로가 변경되었습니다.".into());
        }
        let temp = root.join(&c.part);
        if c.part.ends_with(".stage") && j.direct_tree() {
            let plan = book.plan(&j.id)?;
            if crate::bundle::validate(&plan.entries, j.size)? != (j.files, j.folders) {
                return Err("목록이 다릅니다.".into());
            }
            let list = plan.entries.as_deref().ok_or("목록 없음")?;
            volume_check(&root, Some(j.size - j.bytes))?;
            let prepared = (|| -> R<_> {
                let mut tree = tree::Tree::open(&temp, &mut c, list, fresh)?;
                let prefix = tree.verify(j.bytes, &job, false)?;
                if j.bytes != 0 && format!("{:x}", prefix.clone().finalize()) != c.prefix {
                    return Err("임시 폴더의 내용이 변경되었습니다. 새 전송을 요청하세요.".into());
                }
                let mut current = job.lock().unwrap();
                if current.phase == "cancelled" {
                    return Err("취소되었습니다.".into());
                }
                current.checkpoint = c.clone();
                if current.phase == "reconnecting" {
                    current.phase = "sending".into();
                    current.path.clear()
                }
                book.save(&current)?;
                Ok((tree, prefix))
            })();
            if fresh && prepared.is_err() {
                cleanup(&c)
            }
            let (tree, prefix) = prepared?;
            return Ok(Self {
                progress: book.db()?,
                tree: Some(tree),
                file: None,
                temp,
                root,
                _guards: guards,
                job,
                book,
                prefix,
                chunk: (j.bytes as usize).div_ceil(CHUNK),
                last: None,
                samples: vec![(Instant::now(), j.bytes)],
            });
        }
        let mut file = OpenOptions::new()
            .create_new(fresh)
            .read(true)
            .write(true)
            .share_mode(1)
            .custom_flags(0x00200000)
            .open(&temp)
            .map_err(fail)?;
        let key = file_key(&file)?;
        if !fresh && c.key != key {
            return Err("임시 파일이 교체되었습니다. 새 전송을 요청하세요.".into());
        }
        c.key = key;
        let mut prefix = Sha256::new();
        let mut bytes = j.bytes;
        if bytes > 0 {
            let mut buf = vec![0; CHUNK];
            let mut remain = bytes;
            while remain > 0 && file.metadata().map_err(fail)?.len() >= bytes {
                if job.lock().unwrap().phase == "cancelled" {
                    return Err("취소되었습니다.".into());
                }
                let n = remain.min(CHUNK as u64) as usize;
                file.read_exact(&mut buf[..n]).map_err(fail)?;
                prefix.update(&buf[..n]);
                remain -= n as u64;
            }
            if remain != 0 || format!("{:x}", prefix.clone().finalize()) != c.prefix {
                bytes = 0;
                prefix = Sha256::new();
                file.rewind().map_err(fail)?;
                c.prefix.clear();
            }
        }
        file.set_len(bytes).map_err(fail)?;
        volume_check(
            &root,
            Some(j.size - bytes + if j.folders > 0 { j.size } else { 0 }),
        )?;
        {
            let mut current = job.lock().unwrap();
            if current.phase == "cancelled" {
                drop(file);
                let _ = std::fs::remove_file(temp);
                return Err("취소되었습니다.".into());
            }
            current.bytes = bytes;
            current.checkpoint = c;
            if current.phase == "reconnecting" {
                current.phase = "sending".into();
                current.path.clear()
            }
            book.save(&current)?;
        }
        Ok(Self {
            progress: book.db()?,
            tree: None,
            file: Some(file),
            temp,
            root,
            _guards: guards,
            job,
            book,
            prefix,
            chunk: (bytes as usize).div_ceil(CHUNK),
            last: None,
            samples: vec![(Instant::now(), bytes)],
        })
    }
    pub fn put(&mut self, i: usize, body: &[u8], sha: &str) -> R<u64> {
        let count = body.len().div_ceil(CHUNK);
        if count == 0
            || count > MAX_BATCH
            || sha.len() != count * 65 - 1
            || sha.split(',').count() != count
        {
            return Err("청크 해시 오류".into());
        }
        let verify = || -> R<()> {
            if !body
                .chunks(CHUNK)
                .zip(sha.split(','))
                .all(|(data, expected)| digest(data) == expected)
            {
                return Err("청크 해시 오류".into());
            }
            Ok(())
        };
        // Verify each chunk and update a tentative cumulative digest concurrently.
        let mut next = self.prefix.clone();
        if count > 1 {
            std::thread::scope(|scope| -> R<()> {
                let worker = std::thread::Builder::new()
                    .spawn_scoped(scope, || next.update(body))
                    .map_err(fail)?;
                verify()?;
                worker.join().map_err(|_| "해시 계산 오류".to_string())
            })?;
        } else {
            verify()?;
            next.update(body);
        }
        let mut j = self.job.lock().unwrap();
        if !matches!(j.phase.as_str(), "sending" | "paused") {
            return Err("전송이 중단되었습니다.".into());
        }
        if i.checked_add(count) == Some(self.chunk) && self.last.as_deref() == Some(sha) {
            return Ok(j.bytes);
        }
        if i != self.chunk
            || body.is_empty()
            || body.len() as u64 != (j.size - j.bytes).min((count * CHUNK) as u64)
        {
            return Err("잘못된 청크 위치 또는 길이".into());
        }
        let mut write = || -> R<()> {
            if let Some(tree) = self.tree.as_mut() {
                return tree.put(j.bytes, body);
            }
            let f = self.file.as_mut().ok_or("이미 닫힌 파일")?;
            f.write_all(body).map_err(fail)?;
            f.sync_data().map_err(fail)
        };
        write()?;
        self.prefix = next;
        j.batch_bytes = body.len();
        j.checkpoint.prefix = format!("{:x}", self.prefix.clone().finalize());
        j.expires = crate::model::now() + 7 * 86400;
        j.bytes += body.len() as u64;
        self.last = Some(sha.to_owned());
        self.chunk += count;
        let now = Instant::now();
        self.samples.push((now, j.bytes));
        while self.samples.len() > 2 && self.samples[1].0.elapsed().as_secs_f64() > 5.0 {
            self.samples.remove(0);
        }
        let (then, b) = self.samples[0];
        let rate = (j.bytes - b) as f64 / then.elapsed().as_secs_f64().max(0.001);
        j.history.push(rate);
        if j.history.len() > 60 {
            j.history.remove(0);
        }
        Book::save_on(&self.progress, &j)?;
        Ok(j.bytes)
    }
    pub fn finish(&mut self) -> R<()> {
        {
            let mut j = self.job.lock().unwrap();
            if j.phase == "done" {
                return Ok(());
            }
            if j.bytes != j.size || j.phase != "sending" {
                return Err("전송 상태가 변경되었습니다.".into());
            }
            j.phase = "checking".into();
        }
        let snapshot = self.job.lock().unwrap().clone();
        let mut file = self.file.take();
        let mut stage = if let Some(mut tree) = self.tree.take() {
            let sha = tree.verify(snapshot.size, &self.job, true)?;
            if format!("{:x}", sha.finalize()) != snapshot.hash {
                return Err("폴더 해시 불일치".into());
            }
            drop(tree);
            Some(Stage::verified_tree(self.temp.clone()))
        } else {
            let f = file.as_mut().ok_or("임시 파일 없음")?;
            f.sync_all().map_err(fail)?;
            if f.metadata().map_err(fail)?.len() != snapshot.size {
                return Err("크기 불일치".into());
            }
            if snapshot.folders > 0 {
                let plan = self.book.plan(&snapshot.id)?;
                crate::bundle::validate(&plan.entries, snapshot.size)?;
                Some(Stage::extract(
                    &self.root,
                    f,
                    plan.entries.as_deref().ok_or("목록 없음")?,
                    &self.job,
                )?)
            } else {
                if hash(f)? != snapshot.hash {
                    return Err("파일 해시 불일치".into());
                }
                None
            }
        };
        let mut j = self.job.lock().unwrap();
        if j.phase != "checking" {
            return Err("저장 취소".into());
        }
        let name = j.name.clone();
        let p = Path::new(&name);
        let stem = p.file_stem().and_then(|v| v.to_str()).unwrap_or(&name);
        let suffix = p
            .extension()
            .map(|v| format!(".{}", v.to_string_lossy()))
            .unwrap_or_default();
        let _recheck = lock_dir(&self.root)?;
        for i in 0..10000 {
            let n = if i == 0 {
                name.clone()
            } else {
                format!("{stem} ({i}){suffix}")
            };
            let dest = self.root.join(&n);
            if dest.try_exists().map_err(fail)? {
                continue;
            }
            j.phase = "committing".into();
            j.path = dest.to_string_lossy().into_owned();
            self.book.save(&j)?;
            // Create a new directory entry without replacing any pre-existing file.
            let published = match stage.as_mut() {
                Some(stage) => stage.publish(&dest),
                None => std::fs::hard_link(&self.temp, &dest),
            };
            match published {
                Ok(()) => {
                    drop(file);
                    let mut completed = j.clone();
                    completed.phase = "done".into();
                    completed.checkpoint = Checkpoint::default();
                    self.book.save(&completed)?;
                    *j = completed;
                    return Ok(());
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("NTFS 저장 실패. {e}")),
            }
        }
        Err("사용 가능한 이름이 없습니다.".into())
    }
}
#[cfg(test)]
async fn handle(r: Request<Incoming>, sink: Arc<Mutex<Sink>>, base: String) -> R<String> {
    let path = r.uri().path().to_string();
    if r.method() == "GET" && path == base {
        let s = sink.lock().unwrap();
        let j = s.job.lock().unwrap();
        return Ok(
            serde_json::json!({"state":j.phase,"committed_bytes":j.bytes,"next_index":s.chunk})
                .to_string(),
        );
    }
    if r.method() == "POST" && path == format!("{base}/finish") {
        tokio::task::spawn_blocking(move || sink.lock().unwrap().finish())
            .await
            .map_err(fail)??;
        return Ok(r#"{"state":"completed"}"#.into());
    }
    if r.method() != "PUT" {
        return Err("요청이 올바르지 않습니다.".into());
    }
    let i = path
        .strip_prefix(&format!("{base}/files/1/chunks/"))
        .ok_or("청크 경로 오류")?
        .parse::<usize>()
        .map_err(fail)?;
    let sha = r
        .headers()
        .get("X-Chunk-SHA256")
        .ok_or("해시 필요")?
        .to_str()
        .map_err(fail)?
        .to_owned();
    let data = Limited::new(r.into_body(), CHUNK)
        .collect()
        .await
        .map_err(fail)?
        .to_bytes();
    let bytes = tokio::task::spawn_blocking(move || sink.lock().unwrap().put(i, &data, &sha))
        .await
        .map_err(fail)??;
    Ok(serde_json::json!({"committed_bytes":bytes,"next_index":i+1}).to_string())
}
pub async fn call(tx: &mut Client, method: &str, url: &str, data: Vec<u8>) -> R<serde_json::Value> {
    let mut req = Request::builder()
        .method(method)
        .uri(url)
        .header("Host", "localhost")
        .header("Content-Length", data.len());
    if method == "PUT" {
        req = req.header("X-Chunk-SHA256", digest(&data))
    }
    exchange(
        tx,
        req.body(Upload::Single(Full::from(data))).map_err(fail)?,
    )
    .await
}
async fn exchange(tx: &mut Client, req: Request<Upload>) -> R<serde_json::Value> {
    let r = tx.send_request(req).await.map_err(fail)?;
    let ok = r.status().is_success();
    let b = Limited::new(r.into_body(), 16384)
        .collect()
        .await
        .map_err(fail)?
        .to_bytes();
    if !ok {
        return Err(String::from_utf8_lossy(&b).into_owned());
    }
    serde_json::from_slice(&b).map_err(fail)
}
#[cfg(test)]
async fn ready(job: &Shared) -> R<()> {
    loop {
        let state = job.lock().unwrap().phase.clone();
        match state.as_str() {
            "paused" => tokio::time::sleep(Duration::from_millis(100)).await,
            "sending" => return Ok(()),
            _ => return Err("전송 취소".into()),
        }
    }
}
#[cfg(test)]
pub async fn run(source: PathBuf, root: PathBuf, job: Shared, book: Book) -> R<()> {
    ready(&job).await?;
    let mut f = open_source(&source)?;
    let info = job.lock().unwrap().clone();
    if f.metadata().map_err(fail)?.len() != info.size {
        return Err("원본 크기가 달라졌습니다.".into());
    }
    let (s, c) = pair(false).await?;
    ready(&job).await?;
    let sink = Arc::new(Mutex::new(Sink::start(root, job.clone(), book)?));
    let base = format!("/v1/transfers/{}", info.id);
    let route = base.clone();
    let server = tokio::spawn(async move {
        let service = service_fn(move |req| {
            let sk = sink.clone();
            let key = route.clone();
            async move {
                let resp: Response<Body> = match handle(req, sk, key).await {
                    Ok(body) => Response::new(Full::from(body)),
                    Err(e) => Response::builder().status(409).body(Full::from(e)).unwrap(),
                };
                Ok::<_, Infallible>(resp)
            }
        });
        let _ = hyper::server::conn::http1::Builder::new()
            .serve_connection(TokioIo::new(s), service)
            .await;
    });
    let (mut tx, con) = hyper::client::conn::http1::handshake(TokioIo::new(c))
        .await
        .map_err(fail)?;
    let client = tokio::spawn(con);
    let result = async {
        let mut n = 0;
        let mut i = 0;
        while n < info.size {
            ready(&job).await?;
            let len = (info.size - n).min(CHUNK as u64) as usize;
            let read = tokio::task::spawn_blocking(move || {
                let mut v = vec![0; len];
                f.read_exact(&mut v).map_err(fail)?;
                Ok::<_, String>((f, v))
            })
            .await
            .map_err(fail)??;
            f = read.0;
            ready(&job).await?;
            let ack = call(
                &mut tx,
                "PUT",
                &format!("{base}/files/1/chunks/{i}"),
                read.1,
            )
            .await?;
            n += len as u64;
            i += 1;
            if ack["committed_bytes"].as_u64() != Some(n) {
                return Err("확정 바이트 불일치".into());
            }
        }
        ready(&job).await?;
        call(&mut tx, "POST", &format!("{base}/finish"), vec![]).await?;
        let status = call(&mut tx, "GET", &base, vec![]).await?;
        if status["state"] != "done" || status["committed_bytes"] != info.size {
            return Err("저장 결과 확인 필요".into());
        }
        Ok(())
    }
    .await;
    drop(tx);
    client.abort();
    let _ = server.await;
    result
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn modified_source_never_published() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("source.bin");
        std::fs::write(&p, b"new").unwrap();
        let mut j = Job::new("target.bin".into(), 3, digest(b"old"));
        j.step("accept").unwrap();
        let result = run(
            p.clone(),
            dir.path().into(),
            Arc::new(Mutex::new(j)),
            Book(dir.path().join("db")),
        )
        .await;
        assert!(result.is_err());
        assert!(!dir.path().join("target.bin").exists());
        assert_eq!(std::fs::read(&p).unwrap(), b"new");
    }
    #[tokio::test]
    async fn pause_then_cancel_before_body() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("original.dat");
        std::fs::write(&p, b"data").unwrap();
        let mut j = Job::new("copy.dat".into(), 4, digest(b"data"));
        j.step("accept").unwrap();
        j.step("pause").unwrap();
        let job = Arc::new(Mutex::new(j));
        let task = tokio::spawn(run(
            p,
            d.path().into(),
            job.clone(),
            Book(d.path().join("db")),
        ));
        tokio::time::sleep(Duration::from_millis(130)).await;
        assert!(!task.is_finished());
        job.lock().unwrap().step("cancel").unwrap();
        assert!(task.await.unwrap().is_err());
        assert_eq!(job.lock().unwrap().bytes, 0);
        assert!(!d.path().join("copy.dat").exists());
    }
    #[test]
    fn final_reply_replay() {
        let d = tempfile::tempdir().unwrap();
        let book = Book(d.path().join("db"));
        let mut j = Job::new("photo.dat".into(), 3, digest(b"abc"));
        j.step("accept").unwrap();
        let mut sink = Sink::start(d.path().into(), Arc::new(Mutex::new(j)), book.clone()).unwrap();
        sink.put(0, b"abc", &digest(b"abc")).unwrap();
        sink.finish().unwrap();
        sink.finish().unwrap();
        drop(sink);
        let state = book.load().unwrap();
        assert_eq!(state.len(), 1);
        assert_eq!(state[0].lock().unwrap().phase, "done");
        assert!(!d.path().join("photo (1).dat").exists());
        assert_eq!(std::fs::read(d.path().join("photo.dat")).unwrap(), b"abc");
    }
    #[tokio::test]
    async fn changed_identity() {
        assert!(pair(true).await.is_err());
        assert!(pair(false).await.is_ok())
    }
    #[tokio::test]
    async fn boundaries() {
        let dir = tempfile::tempdir().unwrap();
        let book = Book(dir.path().join("jobs.db"));
        for size in [0, 1, CHUNK - 1, CHUNK, CHUNK + 1, CHUNK * 2 + 19] {
            let data = vec![42u8; size];
            let name = format!("한글 자료 {size}.dat");
            let source = dir.path().join(&name);
            std::fs::write(&source, &data).unwrap();
            let mut j = Job::new(name, size as u64, digest(&data));
            j.step("accept").unwrap();
            let shared = Arc::new(Mutex::new(j));
            run(
                source.clone(),
                dir.path().into(),
                shared.clone(),
                book.clone(),
            )
            .await
            .unwrap();
            let j = shared.lock().unwrap();
            assert_eq!(j.phase, "done");
            assert!(j.path.ends_with("(1).dat"));
            assert_eq!(std::fs::read(&j.path).unwrap(), data);
            assert_eq!(std::fs::read(source).unwrap(), data)
        }
    }
    #[test]
    fn before_approval() {
        let d = tempfile::tempdir().unwrap();
        let j = Arc::new(Mutex::new(Job::new("a".into(), 0, digest(&[]))));
        assert!(Sink::start(d.path().into(), j, Book(d.path().join("db"))).is_err());
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 0)
    }
    #[test]
    fn duplicate_and_invalid() {
        let d = tempfile::tempdir().unwrap();
        let mut j = Job::new("a".into(), 3, digest(b"xyz"));
        j.step("accept").unwrap();
        let job = Arc::new(Mutex::new(j));
        let mut sink = Sink::start(
            d.path().into(),
            job.clone(),
            Book(d.path().join("state.db")),
        )
        .unwrap();
        assert!(sink.put(1, b"abc", &digest(b"abc")).is_err());
        assert!(sink.put(0, b"abc", "bad").is_err());
        for _ in 0..2 {
            assert_eq!(sink.put(0, b"abc", &digest(b"abc")).unwrap(), 3)
        }
        assert!(sink.finish().is_err());
        assert!(!d.path().join("a").exists());
        drop(sink);
        assert!(!std::fs::read_dir(d.path()).unwrap().any(|f| f
            .unwrap()
            .path()
            .extension()
            .is_some_and(|v| v == "part")))
    }
}

#[cfg(test)]
mod direct_tests {
    use super::*;
    use crate::bundle::Plan;
    fn fixture(root: &Path) -> (Shared, Book, Vec<u8>) {
        let src = root.join("bundle");
        std::fs::create_dir_all(src.join("empty")).unwrap();
        let a = vec![5; CHUNK - 47];
        let b = vec![22; CHUNK + 130];
        std::fs::write(src.join("first"), a).unwrap();
        std::fs::write(src.join("second"), b).unwrap();
        let (pick, plan) = Plan::scan(vec![src]).unwrap();
        let stream = plan.stream(pick.size).unwrap();
        let mut data = vec![];
        for start in (0..pick.size).step_by(CHUNK) {
            data.extend_from_slice(
                &stream
                    .read(start, CHUNK.min((pick.size - start) as usize))
                    .unwrap(),
            )
        }
        let mut j = Job::new("copy".into(), pick.size, stream.sha);
        j.files = pick.files;
        j.folders = pick.folders;
        j.binding = "qa".into();
        j.step("accept").unwrap();
        let book = Book(root.join("q.db"));
        book.record(&j.id, &plan).unwrap();
        (Arc::new(Mutex::new(j)), book, data)
    }
    #[test]
    fn direct_resume_cross_file() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let (job, book, data) = fixture(root);
        let mut sink = Sink::start(root.into(), job.clone(), book.clone()).unwrap();
        assert!(sink.tree.is_some() && sink.file.is_none());
        assert!(!root.join("copy").exists());
        let head = &data[..2 * CHUNK];
        let hashes = head.chunks(CHUNK).map(digest).collect::<Vec<_>>().join(",");
        assert!(sink
            .put(
                0,
                head,
                &format!("{},{}", digest(&head[..CHUNK]), digest(b"bad"))
            )
            .is_err());
        assert_eq!(job.lock().unwrap().bytes, 0);
        sink.put(0, head, &hashes).unwrap();
        drop(sink);
        let restored = book.load().unwrap()[0].clone();
        restored.lock().unwrap().phase = "reconnecting".into();
        let mut sink = Sink::start(root.into(), restored.clone(), book).unwrap();
        assert_eq!(restored.lock().unwrap().bytes, head.len() as u64);
        let tail = &data[head.len()..];
        sink.put(2, tail, &digest(tail)).unwrap();
        sink.finish().unwrap();
        for name in ["first", "second"] {
            assert_eq!(
                std::fs::read(root.join("copy").join(name)).unwrap(),
                std::fs::read(root.join("bundle").join(name)).unwrap()
            );
        }
        assert!(root.join("copy/empty").is_dir());
    }
    #[test]
    fn replacement_never_written_or_deleted() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let (job, book, _) = fixture(root);
        let sink = Sink::start(root.into(), job.clone(), book.clone()).unwrap();
        let stage = sink.temp.clone();
        drop(sink);
        let f = stage.join("first");
        std::fs::rename(&f, root.join("old")).unwrap();
        std::fs::write(&f, b"other").unwrap();
        assert!(Sink::start(root.into(), job.clone(), book).is_err());
        cleanup(&job.lock().unwrap().checkpoint);
        assert_eq!(std::fs::read(f).unwrap(), b"other");
    }
    #[test]
    fn direct_cancel_and_limits() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let (job, book, _) = fixture(root);
        let sink = Sink::start(root.into(), job.clone(), book.clone()).unwrap();
        let stage = sink.temp.clone();
        job.lock().unwrap().step("cancel").unwrap();
        drop(sink);
        assert!(!stage.exists());
        let mut j = job.lock().unwrap();
        j.folders = 1;
        j.files = 255;
        assert!(j.direct_tree());
        j.files += 1;
        assert!(!j.direct_tree())
    }
}
