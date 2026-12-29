use crate::bundle::{validate, Manifest, Plan, Stream};
use crate::{
    identity::{self, Channel},
    lab::{call, upload, Sink, MAX_BATCH},
    model::*,
    tailscale::{self, Device, Net},
};
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{body::Incoming, service::service_fn, Request, Response};
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
#[cfg(test)]
use std::path::PathBuf;
use std::{
    convert::Infallible,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpSocket, TcpStream},
    time::{sleep, timeout},
};
type State = Arc<AppState>;
const PORT: u16 = 43821;
#[derive(Serialize, Default, Clone)]
pub struct Pair {
    pub peer: String,
    pub token: String,
    pub label: String,
    pub code: String,
    pub mode: String,
    pub until: u64,
    pub note: String,
}
#[derive(Default)]
pub struct Remote {
    pub watch: Mutex<Option<crate::smart::Watch>>,
    pace: Mutex<Option<Instant>>,
    pub preferences: Mutex<crate::queue::Preferences>,
    pub refresh: std::sync::atomic::AtomicBool,
    pub net: Mutex<Net>,
    pub pair: Mutex<Pair>,
    pub listener: Mutex<String>,
    pub disabled: std::sync::atomic::AtomicBool,
    pub rates: Mutex<std::collections::HashMap<String, Vec<Instant>>>,
}
pub fn reserve(remote: &Remote, rate: u16, bytes: usize) -> Duration {
    let mut clock = remote.pace.lock().unwrap();
    let now = Instant::now();
    let next = clock.unwrap_or(now).max(now)
        + Duration::from_secs_f64(bytes as f64 / (rate as f64 * 1048576.0));
    *clock = Some(next);
    next - now
}
impl Remote {
    pub fn off(&self) -> bool {
        self.disabled.load(std::sync::atomic::Ordering::Relaxed)
    }
    fn rate(&self, key: &str, max: usize) -> R<()> {
        let mut r = self.rates.lock().unwrap();
        let v = r.entry(key.into()).or_default();
        v.retain(|i| i.elapsed().as_secs() < 60);
        if v.len() >= max {
            return Err("잠시 후 다시 시도하세요.".into());
        }
        v.push(Instant::now());
        Ok(())
    }
}
pub fn lookup(s: &AppState, id: &str) -> R<(Net, Device)> {
    let n = s.remote.net.lock().unwrap().clone();
    if n.scope.is_empty() {
        return Err("Tailscale 신원 확인 필요".into());
    }
    let peer = n
        .peers
        .iter()
        .find(|p| p.id == id)
        .cloned()
        .ok_or("상대 기기를 확인할 수 없습니다.")?;
    Ok((n, peer))
}
async fn verify(s: &State, n: &Net, d: &Device) -> R<()> {
    if lookup(s, &d.id)?.0.scope != n.scope {
        return Err("계정이 변경되었습니다.".into());
    }
    #[cfg(test)]
    if n.ip.starts_with("127.") {
        return Ok(());
    }
    tailscale::who(&d.ip, &d.id).await
}
pub async fn monitor(s: State) {
    let mut bound = String::new();
    let mut task: Option<tokio::task::JoinHandle<()>> = None;
    loop {
        let n = tailscale::network().await;
        let addr = n.ip.parse::<IpAddr>().ok().filter(|ip| match ip {
            IpAddr::V4(v) => v.octets()[0] == 100 && (64..128).contains(&v.octets()[1]),
            IpAddr::V6(v) => v.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
        });
        let wanted = if s.remote.off() || n.scope.is_empty() || addr.is_none() {
            String::new()
        } else {
            format!("{}:{}", n.scope, n.ip)
        };
        *s.remote.net.lock().unwrap() = n;
        if bound != wanted || wanted.is_empty() || task.as_ref().is_some_and(|t| t.is_finished()) {
            if let Some(t) = task.take() {
                t.abort();
                let _ = t.await;
            }
            bound.clear();
            let status = if wanted.is_empty() {
                if s.remote.off() {
                    "수신 꺼짐"
                } else {
                    "수신 주소 확인 필요"
                }
            } else if let Ok(l) = TcpListener::bind(SocketAddr::new(addr.unwrap(), PORT)).await {
                bound = wanted;
                task = Some(tokio::spawn(listen(l, s.clone())));
                "수신 대기 중"
            } else {
                "43821 포트 열기 실패"
            };
            *s.remote.listener.lock().unwrap() = status.into();
        }
        for _ in 0..15 {
            sleep(Duration::from_secs(1)).await;
            if s.remote.off() && !bound.is_empty()
                || s.remote
                    .refresh
                    .swap(false, std::sync::atomic::Ordering::Relaxed)
            {
                break;
            }
        }
    }
}
pub async fn listen(l: TcpListener, s: State) {
    let slots = Arc::new(tokio::sync::Semaphore::new(8));
    while let Ok((socket, addr)) = l.accept().await {
        let Ok(permit) = slots.clone().try_acquire_owned() else {
            continue;
        };
        let n = s.remote.net.lock().unwrap().clone();
        let Some(d) = n
            .peers
            .iter()
            .find(|p| p.ip == addr.ip().to_string())
            .cloned()
        else {
            continue;
        };
        let app = s.clone();
        tokio::spawn(async move {
            let _permit = permit;
            if app.remote.off() || app.remote.rate(&d.id, 16).is_err() {
                return;
            }
            let _ = incoming(socket, app, n, d).await;
        });
    }
}
fn pin(s: &State, n: &Net, d: &Device) -> R<Vec<u8>> {
    s.book
        .pin(&n.scope, &d.id)?
        .ok_or("먼저 기기를 페어링하세요.".into())
}
fn trusted(s: &State, n: &Net, d: &Device, cert: &[u8]) -> bool {
    lookup(s, &d.id).is_ok_and(|(cur, p)| cur.scope == n.scope && cur.ip == n.ip && p.ip == d.ip)
        && pin(s, n, d).is_ok_and(|c| c == cert)
}
async fn dial(n: &Net, d: &Device) -> R<TcpStream> {
    let me = n.ip.parse::<IpAddr>().map_err(fail)?;
    let socket = if me.is_ipv4() {
        TcpSocket::new_v4()
    } else {
        TcpSocket::new_v6()
    }
    .map_err(fail)?;
    socket.bind(SocketAddr::new(me, 0)).map_err(fail)?;
    let stream = socket
        .connect(SocketAddr::new(d.ip.parse().map_err(fail)?, PORT))
        .await
        .map_err(|_| "상대 앱과 TCP 43821 접근 권한을 확인하세요.")?;
    stream.set_nodelay(true).map_err(fail)?;
    Ok(stream)
}
async fn incoming(mut socket: TcpStream, s: State, n: Net, d: Device) -> R<()> {
    socket.set_nodelay(true).map_err(fail)?;
    let mode = timeout(Duration::from_secs(4), socket.read_u8())
        .await
        .map_err(fail)?
        .map_err(fail)?;
    if mode == 1 {
        let token = {
            let mut p = s.remote.pair.lock().unwrap();
            if p.peer != d.id || p.mode != "listen" || p.until <= now() {
                return Err("등록 대기 아님".into());
            }
            p.mode = "connecting".into();
            p.token.clone()
        };
        register(s, n, d, Some(socket), token).await;
        return Ok(());
    }
    if mode != 2 || s.remote.off() {
        return Err("수신 불가".into());
    }
    let cert = pin(&s, &n, &d)?;
    verify(&s, &n, &d).await?;
    let (tls, _, _) = timeout(
        Duration::from_secs(10),
        identity::connect(
            socket,
            s.book.clone(),
            n.scope.clone(),
            Some(cert.clone()),
            true,
        ),
    )
    .await
    .map_err(fail)??;
    receive(tls, s, n, d, cert).await
}
pub fn begin(s: State, id: String, listen: bool) -> R<()> {
    let (n, d) = lookup(&s, &id)?;
    if s.book.pin(&n.scope, &id)?.is_some() {
        return Err("이미 등록한 기기입니다.".into());
    }
    if listen && *s.remote.listener.lock().unwrap() != "수신 대기 중" {
        return Err("수신이 가능한지 확인하세요.".into());
    }
    s.remote.rate(&format!("pair:{id}"), 3)?;
    let token = uuid::Uuid::new_v4().to_string();
    {
        let mut p = s.remote.pair.lock().unwrap();
        if !p.mode.is_empty() && p.until > now() {
            return Err("다른 등록이 진행 중입니다.".into());
        }
        *p = Pair {
            peer: id,
            label: format!("{} · {}", d.name, d.ip),
            token: token.clone(),
            mode: if listen { "listen" } else { "connecting" }.into(),
            until: now() + 120,
            ..Default::default()
        };
    }
    if !listen {
        tauri::async_runtime::spawn(register(s, n, d, None, token));
    }
    Ok(())
}
async fn register(s: State, n: Net, d: Device, socket: Option<TcpStream>, token: String) {
    let r = timeout(Duration::from_secs(125), async {
        verify(&s, &n, &d).await?;
        let server = socket.is_some();
        let (mut tls, cert, code) = timeout(Duration::from_secs(14), async {
            let stream = match socket {
                Some(x) => x,
                None => dial(&n, &d).await?,
            };
            identity::connect(stream, s.book.clone(), n.scope.clone(), None, server).await
        })
        .await
        .map_err(fail)??;
        {
            let mut p = s.remote.pair.lock().unwrap();
            if p.token != token || p.until <= now() {
                return Err("등록 취소".to_string());
            }
            p.mode = "compare".into();
            p.code = code;
        }
        let mut sent = false;
        let mut got = false;
        loop {
            let confirmed = {
                let p = s.remote.pair.lock().unwrap();
                if p.token != token || p.until <= now() {
                    return Err("등록 만료".into());
                }
                p.mode == "confirmed"
            };
            if confirmed && !sent {
                tls.write_u8(1).await.map_err(fail)?;
                tls.flush().await.map_err(fail)?;
                sent = true
            }
            if sent && got {
                break;
            }
            if !got {
                if let Ok(byte) = timeout(Duration::from_millis(200), tls.read_u8()).await {
                    if byte.map_err(fail)? != 1 {
                        return Err("상대가 취소했습니다.".into());
                    }
                    got = true
                }
            } else {
                sleep(Duration::from_millis(180)).await
            }
        }
        verify(&s, &n, &d).await?;
        let p = s.remote.pair.lock().unwrap();
        if p.token != token || p.until <= now() || p.mode != "confirmed" {
            return Err("등록 만료".into());
        }
        s.book.trust(&n.scope, &d.id, &cert)
    })
    .await;
    let mut p = s.remote.pair.lock().unwrap();
    if p.token == token {
        *p = Pair {
            note: match r {
                Ok(Ok(())) => "페어링 완료".into(),
                _ => "등록 실패 · 양쪽 앱에서 상대 기기와 수신 대기 상태를 확인하세요.".into(),
            },
            ..Default::default()
        }
    }
}
pub fn insert(s: &State, mut j: Job, plan: &Plan) -> R<Shared> {
    let mut list = s.jobs.lock().unwrap();
    crate::queue::admit(s, &list, &mut j)?;
    if s.book
        .db()?
        .query_row("SELECT COUNT(*) FROM log WHERE id=?", [&j.id], |r| {
            r.get::<_, i64>(0)
        })
        .map_err(fail)?
        > 0
    {
        return Err("이미 처리한 요청입니다.".into());
    }
    s.book.record(&j.id, plan)?;
    s.book.save(&j)?;
    let shared = Arc::new(Mutex::new(j));
    list.insert(0, shared.clone());
    Ok(shared)
}
fn stop(s: &State, job: &Shared, reason: &str) {
    let mut j = job.lock().unwrap();
    if j.running() || j.phase == "queued" {
        if !j.received
            && matches!(j.phase.as_str(), "sending" | "reconnecting")
            && j.attempts < 5
            && s.remote.preferences.lock().unwrap().resume
        {
            j.retry_at = now() + (5 << j.attempts)
        } else {
            j.retry_at = 0
        }
        j.phase = if !j.binding.is_empty()
            && j.phase != "committing"
            && !matches!(j.phase.as_str(), "queued" | "pending" | "preparing")
        {
            "disconnected"
        } else {
            "error"
        }
        .into();
        j.path = if j.path.is_empty() {
            reason.to_string()
        } else {
            format!("저장 결과 확인 필요 · {}", j.path)
        };
        let _ = s.book.save(&j);
    }
    s.selected.lock().unwrap().remove(&j.id);
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Offer {
    id: String,
    name: String,
    size: u64,
    hash: String,
    entries: Manifest,
    resume: bool,
}
impl Offer {
    fn binding(&self, n: &Net, d: &Device, cert: &[u8]) -> R<String> {
        Ok(digest(
            &serde_json::to_vec(&(
                &n.scope,
                &d.id,
                digest(cert),
                &self.id,
                &self.name,
                self.size,
                &self.hash,
                &self.entries,
            ))
            .map_err(fail)?,
        ))
    }
}
pub fn revoke(s: &State, n: &Net, d: &Device) -> R<()> {
    let cert = pin(s, n, d)?;
    let jobs = s.jobs.lock().unwrap();
    for job in jobs.iter() {
        let mut j = job.lock().unwrap();
        if j.binding.is_empty()
            || (!j.running() && !matches!(j.phase.as_str(), "disconnected" | "queued" | "held"))
        {
            continue;
        }
        let p = s.book.plan(&j.id)?;
        if p.peer != d.id || make_offer(&j, &p, false).binding(n, d, &cert)? != j.binding {
            continue;
        }
        if j.phase != "committing" {
            let dormant = j.phase == "disconnected";
            j.step("cancel")?;
            s.book.save(&j)?;
            if dormant && j.received {
                crate::lab::cleanup(&j.checkpoint)
            }
        }
    }
    {
        let mut slot = s.remote.watch.lock().unwrap();
        if slot.as_ref().is_some_and(|w| w.peer == d.id) {
            slot.take();
        }
    }
    crate::comfort::clear(&s.book, &n.scope, &d.id)?;
    s.book.remove(&n.scope, &d.id)
}
pub fn automatic(s: &State, job: &Shared) -> R<()> {
    let j = job.lock().unwrap().clone();
    if !j.received || j.phase != "pending" || j.binding.is_empty() {
        return Ok(());
    }
    let (n, d) = lookup(s, &j.peer_id)?;
    let cert = pin(s, &n, &d)?;
    if let Some((path, key, true)) = crate::comfort::rule(&s.book, &n.scope, &d.id, &digest(&cert))?
    {
        let plan = s.book.plan(&j.id)?;
        if make_offer(&j, &plan, false).binding(&n, &d, &cert)? == j.binding {
            crate::comfort::accept(s, job, path, Some(key))?;
        }
    }
    Ok(())
}
pub fn restart(s: &State, job: &Shared, received: bool, binding: &str) -> R<()> {
    let jobs = s.jobs.lock().unwrap();
    if !crate::queue::available(s, &jobs, received) {
        return Err("다른 전송이 진행 중입니다.".into());
    }
    let mut j = job.lock().unwrap();
    j.expire();
    if j.phase != "disconnected"
        || j.received != received
        || binding.is_empty()
        || j.binding != binding
    {
        return Err("전송 기록 또는 상대 기기가 달라졌습니다.".into());
    }
    j.retry_at = 0;
    j.phase = "reconnecting".into();
    j.path.clear();
    j.history.clear();
    s.book.save(&j)
}
mod delta;
struct Session {
    previous: std::sync::OnceLock<Option<delta::Previous>>,
    job: Option<Shared>,
    sink: Option<Sink>,
    last: Instant,
}
impl Session {
    fn process(
        &mut self,
        s: &State,
        d: &Device,
        method: &str,
        path: &str,
        body: Bytes,
        sha: &str,
    ) -> R<String> {
        self.last = Instant::now();
        if path == "/v1/transfers" && method == "POST" && self.job.is_none() {
            let offer: Offer = serde_json::from_slice(&body).map_err(fail)?;
            if !valid(&offer.name)
                || offer.size > 1 << 40
                || offer.hash.len() != 64
                || !offer.hash.bytes().all(|c| c.is_ascii_hexdigit())
                || !uuid::Uuid::parse_str(&offer.id)
                    .is_ok_and(|u| u.get_version_num() == 4 && u.to_string() == offer.id)
            {
                return Err("파일 제안 오류".into());
            }
            let (files, folders) = validate(&offer.entries, offer.size)?;
            let (n, _) = lookup(s, &d.id)?;
            let binding = offer.binding(&n, d, &pin(s, &n, d)?)?;
            if offer.resume {
                let job = s
                    .jobs
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|j| j.lock().unwrap().id == offer.id)
                    .cloned()
                    .ok_or("전송 기록 없음")?;
                let old = job.lock().unwrap().clone();
                if !old.received || old.binding != binding {
                    return Err("기존 요청과 다릅니다.".into());
                }
                if old.phase == "done" || old.phase == "cancelled" {
                    self.job = Some(job);
                    return Ok("{}".into());
                }
                restart(s, &job, true, &binding)?;
                self.job = Some(job.clone());
                self.sink = Some(Sink::start(old.checkpoint.root, job, s.book.clone())?);
                return Ok("{}".into());
            }
            let plan = Plan::incoming(d.id.clone(), offer.entries);
            let mut j = Job::new(offer.name, offer.size, offer.hash);
            j.binding = binding;
            j.files = files;
            j.folders = folders;
            j.id = offer.id;
            j.peer_id = d.id.clone();
            j.peer = format!("{} · {}", d.name, d.ip);
            let job = insert(s, j, &plan)?;
            if job.lock().unwrap().phase == "pending" {
                let _ = automatic(s, &job);
            }
            self.job = Some(job);
            return Ok(r#"{"state":"pending"}"#.into());
        }
        let job = self.job.as_ref().ok_or("승인 필요")?.clone();
        let (id, phase) = {
            let mut j = job.lock().unwrap();
            j.expire();
            (j.id.clone(), j.phase.clone())
        };
        let base = format!("/v1/transfers/{id}");
        if path == base && method == "GET" {
            let j = job.lock().unwrap();
            return Ok(serde_json::json!({"state":if j.phase=="queued"{"pending"}else{&j.phase},"max_batch":MAX_BATCH,"smart":true,"pipeline":WINDOW,"waiting":j.phase=="queued","committed_bytes":j.bytes}).to_string());
        }
        if method == "POST" && path == format!("{base}/cancel") {
            let mut j = job.lock().unwrap();
            j.step("cancel")?;
            s.book.save(&j)?;
            return Ok("{}".into());
        }
        if matches!(
            phase.as_str(),
            "paused" | "cancelled" | "expired" | "declined"
        ) {
            return Ok(serde_json::json!({"state":phase}).to_string());
        }
        if phase != "sending" {
            return Err("승인 필요".into());
        }
        if method == "POST" && path == format!("{base}/reuse") {
            return self.reuse(s, d, &job, &body);
        }
        if self.sink.is_none() {
            let dest = s
                .selected
                .lock()
                .unwrap()
                .remove(&id)
                .ok_or("저장 위치 없음")?;
            self.sink = Some(Sink::start(dest, job.clone(), s.book.clone())?);
        }
        let sink = self.sink.as_mut().unwrap();
        if method == "POST" && path == format!("{base}/finish") {
            sink.finish()?;
            return Ok(r#"{"state":"done"}"#.into());
        }
        if method != "PUT" {
            return Err("잘못된 요청".into());
        }
        let index = path
            .strip_prefix(&format!("{base}/files/1/chunks/"))
            .ok_or("청크 위치 오류")?
            .parse::<usize>()
            .map_err(fail)?;
        let start = Instant::now();
        let bytes = sink.put(index, &body, sha)?;
        let ms = start.elapsed().as_millis() as u64;
        job.lock().unwrap().commit_ms = Some(ms);
        Ok(serde_json::json!({"committed_bytes":bytes,"commit_ms":ms}).to_string())
    }
}
const WINDOW: usize = 16;
const GROUP: usize = 4;

// A request carries up to four ordered groups. One group may be in disk I/O
// while the following group is read from TLS. Only the writer commits progress.
async fn pipeline(
    r: Request<Incoming>,
    ctx: Arc<Mutex<Session>>,
    s: State,
    n: Net,
    d: Device,
    proof: Vec<u8>,
    sha: String,
) -> R<String> {
    let parts = sha.split(',').count();
    if !(1..=WINDOW).contains(&parts)
        || !sha
            .split(',')
            .all(|x| x.len() == 64 && x.bytes().all(|c| c.is_ascii_hexdigit()))
    {
        return Err("청크 목록 오류".into());
    }
    let len = r
        .headers()
        .get("content-length")
        .and_then(|h| h.to_str().ok()?.parse::<usize>().ok())
        .filter(|&v| v <= parts * CHUNK && v > (parts - 1) * CHUNK)
        .ok_or("청크 크기 오류")?;
    let path = r.uri().path().to_owned();
    let (base, index) = path.rsplit_once('/').ok_or("경로 오류")?;
    let index = index.parse::<usize>().map_err(fail)?;
    let base = base.to_string();
    {
        let c = ctx.lock().unwrap();
        let j = c.job.as_ref().ok_or("승인 필요")?.lock().unwrap();
        if base != format!("/v1/transfers/{}/files/1/chunks", j.id)
            || index != j.bytes as usize / CHUNK
            || len as u64 != (j.size - j.bytes).min((parts * CHUNK) as u64)
        {
            return Err("잘못된 청크 위치".into());
        }
    }
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Bytes>(1);
    let task = tokio::task::spawn_blocking(move || -> R<String> {
        let hashes: Vec<_> = sha.split(',').collect();
        let mut total_ms = 0u64;
        let mut done = 0;
        for (k, group) in hashes.chunks(GROUP).enumerate() {
            let bytes = rx.blocking_recv().ok_or("전송 중단")?;
            if s.remote.off() || !trusted(&s, &n, &d, &proof) {
                return Err("신뢰 해제".into());
            }
            let route = format!("{base}/{}", index + k * GROUP);
            let reply =
                ctx.lock()
                    .unwrap()
                    .process(&s, &d, "PUT", &route, bytes, &group.join(","))?;
            let obj: serde_json::Value = serde_json::from_str(&reply).map_err(fail)?;
            if obj.get("state").is_some() {
                return Ok(reply);
            }
            total_ms += obj["commit_ms"].as_u64().unwrap_or(0);
            done = obj["committed_bytes"].as_u64().ok_or("저장 확인 오류")?;
        }
        Ok(serde_json::json!({"committed_bytes":done,"commit_ms":total_ms}).to_string())
    });
    let mut input = Limited::new(r.into_body(), len);
    let mut left = len;
    let mut buf = bytes::BytesMut::with_capacity(left.min(GROUP * CHUNK));
    while let Some(frame) = input.frame().await {
        if let Ok(mut data) = frame.map_err(fail)?.into_data() {
            while !data.is_empty() {
                let size = left.min(GROUP * CHUNK);
                if size == 0 {
                    return Err("초과 데이터".into());
                }
                buf.extend_from_slice(&data.split_to((size - buf.len()).min(data.len())));
                if buf.len() == size {
                    let _ = tx.send(buf.freeze()).await;
                    left -= size;
                    buf = bytes::BytesMut::with_capacity(left.min(GROUP * CHUNK));
                }
            }
        }
    }
    drop(tx);
    let result = task.await.map_err(fail)??;
    if left != 0 {
        return Err("불완전한 청크".into());
    }
    Ok(result)
}
async fn receive(tls: Channel, s: State, n: Net, d: Device, cert: Vec<u8>) -> R<()> {
    let session = Arc::new(Mutex::new(Session {
        job: None,
        sink: None,
        previous: Default::default(),
        last: Instant::now(),
    }));
    let (st, ctx, peer) = (s.clone(), session.clone(), d.clone());
    let scope = n.clone();
    let proof = cert.clone();
    let svc = service_fn(move |r: Request<Incoming>| {
        let (st, ctx, peer, scope, proof) = (
            st.clone(),
            ctx.clone(),
            peer.clone(),
            scope.clone(),
            proof.clone(),
        );
        async move {
            if r.uri().path().starts_with("/v1/probe/") {
                let allowed = ctx.lock().unwrap().job.is_none()
                    && !st.remote.off()
                    && trusted(&st, &scope, &peer, &proof);
                let res = if allowed {
                    probe::respond(&st, &peer, r).await
                } else {
                    Err("신뢰 해제".into())
                };
                return Ok::<_, Infallible>(match res {
                    Ok(bytes) => Response::new(Full::new(bytes)),
                    Err(_) => Response::builder()
                        .status(403)
                        .body(Full::new(Bytes::new()))
                        .unwrap(),
                });
            }
            let res: R<String> = async {
                let path = r.uri().path().to_owned();
                let method = r.method().to_string();
                let sha = r
                    .headers()
                    .get("x-chunk-sha256")
                    .and_then(|h| h.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                if method == "PUT" {
                    let allowed = ctx.lock().unwrap().job.as_ref().is_some_and(|j| {
                        matches!(
                            j.lock().unwrap().phase.as_str(),
                            "sending" | "paused" | "cancelled"
                        )
                    });
                    if !allowed {
                        return Err("수신 승인 필요".into());
                    }
                    if r.headers().contains_key("x-ferry-pipeline") {
                        return pipeline(r, ctx, st, scope, peer, proof, sha).await;
                    }
                }
                let encoded = method == "PUT" && r.headers().contains_key("x-ferry-zlib");
                if encoded && sha.len() != 64 {
                    return Err("압축 블록 오류".into());
                }
                let cap = if method == "PUT" {
                    let parts = sha.split(',').count();
                    if parts > MAX_BATCH
                        || !sha
                            .split(',')
                            .all(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
                    {
                        return Err("청크 목록 오류".into());
                    }
                    parts * CHUNK
                } else if path == "/v1/transfers" {
                    CHUNK
                } else {
                    8192
                };
                let body = if method == "PUT" {
                    // Bound allocation by the admitted job and hash count. Copy each TLS
                    // frame once instead of retaining all frames then joining them.
                    let len = r
                        .headers()
                        .get("content-length")
                        .and_then(|v| v.to_str().ok()?.parse::<usize>().ok())
                        .filter(|&n| n <= cap && n > cap - CHUNK)
                        .ok_or("청크 길이 오류")?;
                    let mut input = Limited::new(r.into_body(), len);
                    let mut buf = bytes::BytesMut::with_capacity(len);
                    while let Some(frame) = input.frame().await {
                        if let Ok(data) = frame.map_err(fail)?.into_data() {
                            buf.extend_from_slice(&data)
                        }
                    }
                    if buf.len() != len {
                        return Err("불완전한 청크".into());
                    }
                    buf.freeze()
                } else {
                    Limited::new(r.into_body(), cap)
                        .collect()
                        .await
                        .map_err(fail)?
                        .to_bytes()
                };
                tokio::task::spawn_blocking(move || {
                    if st.remote.off() || !trusted(&st, &scope, &peer, &proof) {
                        return Err("신뢰 해제".into());
                    }
                    let body = if encoded {
                        Bytes::from(crate::smart::unpack(&body)?)
                    } else {
                        body
                    };
                    ctx.lock()
                        .unwrap()
                        .process(&st, &peer, &method, &path, body, &sha)
                })
                .await
                .map_err(fail)?
            }
            .await;
            let response: Response<Full<Bytes>> = match res {
                Ok(v) => Response::new(Full::from(v)),
                Err(_) => Response::builder()
                    .status(409)
                    .body(Full::from("전송 승인 또는 저장 상태를 확인하세요."))
                    .unwrap(),
            };
            Ok::<_, Infallible>(response)
        }
    });
    let conn = hyper::server::conn::http1::Builder::new()
        .max_buf_size(32768)
        .serve_connection(TokioIo::new(tls), svc);
    tokio::pin!(conn);
    loop {
        tokio::select! {
        _=&mut conn=>break,
        _=sleep(Duration::from_secs(2))=>{
        if s.remote.off()||!trusted(&s,&n,&d,&cert){break}
        if let Ok(c)=session.try_lock(){if c.last.elapsed().as_secs()>90{break}}
        }
        }
    }
    let j = {
        let mut c = session.lock().unwrap();
        drop(c.sink.take());
        c.job.take()
    };
    if let Some(job) = j {
        stop(&s, &job, "송신 연결이 종료되었습니다.")
    }
    Ok(())
}
pub async fn retry(s: State, job: Shared) -> R<()> {
    let info = job.lock().unwrap().clone();
    if info.received || info.phase != "disconnected" {
        return Err("보낸 PC에서만 이어보낼 수 있습니다.".into());
    }
    let plan = s.book.plan(&info.id)?;
    let (n, d) = lookup(&s, &plan.peer)?;
    if !d.online {
        return Err("상대 PC가 오프라인입니다.".into());
    }
    let binding = make_offer(&info, &plan, true).binding(&n, &d, &pin(&s, &n, &d)?)?;
    restart(&s, &job, false, &binding)?;
    let size = info.size;
    let data = tokio::task::spawn_blocking(move || plan.stream(size))
        .await
        .map_err(fail)
        .and_then(|r| r);
    let data = match data {
        Ok(stream) if stream.sha == info.hash => stream,
        _ => {
            let e = "원본이 변경되었거나 읽을 수 없습니다. 원본을 복구하거나 새로 보내세요.";
            stop(&s, &job, e);
            job.lock().unwrap().retry_at = 0;
            return Err(e.into());
        }
    };
    if job.lock().unwrap().phase == "reconnecting" {
        tauri::async_runtime::spawn(send(s, n, d, data, job));
    }
    Ok(())
}
pub async fn launch_queued(s: State, job: Shared) {
    let result: R<()> = async {
        let info = job.lock().unwrap().clone();
        let plan = s.book.plan(&info.id)?;
        let (n, d) = lookup(&s, &plan.peer)?;
        if !d.online
            || make_offer(&info, &plan, false).binding(&n, &d, &pin(&s, &n, &d)?)? != info.binding
        {
            return Err("기기 연결 또는 페어링이 변경되었습니다.".into());
        }
        let data = tokio::task::spawn_blocking(move || plan.stream(info.size))
            .await
            .map_err(fail)??;
        if data.sha != info.hash {
            return Err("대기 중 원본이 변경되었습니다. 다시 선택하세요.".into());
        }
        {
            let mut j = job.lock().unwrap();
            if j.phase != "preparing" {
                return Ok(());
            }
            j.phase = "pending".into();
            j.until = now() + 120;
            s.book.save(&j)?;
        }
        send(s.clone(), n, d, data, job.clone()).await;
        Ok(())
    }
    .await;
    if let Err(reason) = result {
        stop(&s, &job, &reason)
    }
}
fn make_offer(j: &Job, p: &Plan, resume: bool) -> Offer {
    Offer {
        id: j.id.clone(),
        name: j.name.clone(),
        size: j.size,
        hash: j.hash.clone(),
        entries: p.entries.clone(),
        resume,
    }
}
pub fn outgoing(s: &State, n: &Net, d: &Device, mut j: Job, mut plan: Plan) -> R<Shared> {
    plan.peer = d.id.clone();
    j.received = false;
    j.peer_id = d.id.clone();
    j.peer = d.name.clone();
    j.binding = make_offer(&j, &plan, false).binding(n, d, &pin(s, n, d)?)?;
    insert(s, j, &plan)
}
// Short requests grow the pipeline, slow paths retain frequent checkpoints.
fn next_batch(current: usize, limit: usize, elapsed: Duration) -> usize {
    let next = match elapsed.as_millis() {
        0..=650 => current * 2,
        1500.. => current / 2,
        _ => current,
    };
    next.clamp(1, limit)
}
pub async fn send(s: State, n: Net, d: Device, source: Stream, job: Shared) {
    let res = send_inner(&s, n, d, source, &job).await;
    if let Err(e) = res {
        stop(&s, &job, &e)
    }
}
async fn transfer_channel(s: &State, n: &Net, d: &Device, cert: &[u8]) -> R<Channel> {
    let (tls, _, _) = timeout(Duration::from_secs(15), async {
        let stream = dial(n, d).await?;
        identity::connect(
            stream,
            s.book.clone(),
            n.scope.clone(),
            Some(cert.to_vec()),
            false,
        )
        .await
    })
    .await
    .map_err(|_| "연결 시간 초과 · TCP 43821과 수신 상태를 확인하세요.")??;

    Ok(tls)
}
mod probe;
pub use probe::measure;
async fn send_inner(s: &State, n: Net, d: Device, source: Stream, job: &Shared) -> R<()> {
    let info = job.lock().unwrap().clone();
    let cert = pin(s, &n, &d)?;
    verify(s, &n, &d).await?;
    let tls = transfer_channel(s, &n, &d, &cert).await?;
    let (mut tx, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
        .await
        .map_err(fail)?;
    tokio::spawn(conn);
    let progress = s.book.db()?;
    let f = Arc::new(source);
    let base = format!("/v1/transfers/{}", info.id);
    let offer = make_offer(&info, &s.book.plan(&info.id)?, info.phase == "reconnecting");
    if offer.binding(&n, &d, &cert)? != info.binding {
        return Err("페어링 정보가 바뀌었습니다.".into());
    }
    if !trusted(s, &n, &d, &cert) {
        return Err("기기 등록 상태를 확인하세요.".into());
    }
    timeout(
        Duration::from_secs(if offer.resume { 3600 } else { 60 }),
        call(
            &mut tx,
            "POST",
            "/v1/transfers",
            serde_json::to_vec(&offer).map_err(fail)?,
        ),
    )
    .await
    .map_err(fail)??;
    let mut index = 0;
    let mut batch = 1usize;
    let mut limit = 1usize;
    let mut piped = false;
    let mut smart = false;
    let mut reuse = true;
    let mut misses = 0usize;
    let mut samples = std::collections::VecDeque::new();
    let mut approved = false;
    loop {
        let (phase, nbytes) = {
            let j = job.lock().unwrap();
            (j.phase.clone(), j.bytes)
        };
        if !trusted(s, &n, &d, &cert) {
            return Err("신뢰 해제 또는 네트워크 변경".into());
        }
        if phase == "cancelled" || phase == "expired" {
            let _ = timeout(
                Duration::from_secs(5),
                call(&mut tx, "POST", &format!("{base}/cancel"), vec![]),
            )
            .await;
            return Ok(());
        }
        if !approved || phase == "paused" {
            let status = timeout(Duration::from_secs(20), call(&mut tx, "GET", &base, vec![]))
                .await
                .map_err(fail)??;
            let state = status["state"].as_str().unwrap_or("");
            if status["waiting"] == true {
                let mut j = job.lock().unwrap();
                if j.phase == "pending" {
                    j.until = now() + 120
                }
            }
            if matches!(state, "declined" | "expired" | "cancelled") {
                let mut j = job.lock().unwrap();
                j.phase = state.into();
                s.book.save(&j)?;
                return Ok(());
            }
            if state == "done" && offer.resume && status["committed_bytes"] == info.size {
                let mut j = job.lock().unwrap();
                j.phase = "done".into();
                j.bytes = j.size;
                s.book.save(&j)?;
                return Ok(());
            }
            if !matches!(state, "pending" | "paused" | "sending") {
                return Err("수신 오류".into());
            }
            if state != "sending" || phase == "paused" {
                samples.clear();
                sleep(Duration::from_millis(
                    if state == "pending" && phase != "paused" && status["waiting"] != true {
                        200
                    } else {
                        700
                    },
                ))
                .await;
                continue;
            }
            limit = status["max_batch"]
                .as_u64()
                .unwrap_or(1)
                .clamp(1, MAX_BATCH as u64) as usize;
            smart = status["smart"] == true;
            if let Some(v) = status["pipeline"].as_u64() {
                limit = v.clamp(1, WINDOW as u64) as usize;
                piped = true;
            }
            batch = batch.min(limit);
            approved = true;
            let mut j = job.lock().unwrap();
            if matches!(j.phase.as_str(), "pending" | "reconnecting" | "sending") {
                let confirmed = status["committed_bytes"].as_u64().ok_or("확인 위치 없음")?;
                if confirmed > info.size
                    || (confirmed != info.size && confirmed % CHUNK as u64 != 0)
                    || (!offer.resume && j.phase == "pending" && confirmed != 0)
                {
                    return Err("잘못된 이어받기 위치".into());
                }
                if confirmed != j.bytes {
                    samples.clear()
                }
                j.bytes = confirmed;
                index = (confirmed as usize).div_ceil(CHUNK);
                j.phase = "sending".into();
                s.book.save(&j)?
            }
            continue;
        }
        if smart && reuse && misses == 0 && (nbytes < info.size || info.size == 0) {
            let count = (info.size - nbytes).div_ceil(CHUNK as u64).min(64) as usize;
            let hashes = f.hash_list(index, count)?;
            let reply = timeout(
                Duration::from_secs(3600),
                call(
                    &mut tx,
                    "POST",
                    &format!("{base}/reuse"),
                    serde_json::to_vec(&(nbytes, hashes)).map_err(fail)?,
                ),
            )
            .await
            .map_err(fail)??;
            if matches!(reply["state"].as_str(), Some("paused" | "cancelled")) {
                approved = false;
                continue;
            }
            if reply["duplicate"] == true && reply["committed_bytes"] == info.size {
                let mut j = job.lock().unwrap();
                if j.phase == "cancelled" {
                    return Ok(());
                }
                j.phase = "done".into();
                j.bytes = info.size;
                j.reused = info.size;
                s.book.save(&j)?;
                return Ok(());
            }
            reuse = reply["available"] == true;
            if reuse {
                let end = reply["committed_bytes"]
                    .as_u64()
                    .ok_or("재사용 위치 오류")?;
                if end < nbytes
                    || end > info.size
                    || end - nbytes > (count * CHUNK) as u64
                    || (end != info.size && end % CHUNK as u64 != 0)
                {
                    return Err("블록 위치 오류".into());
                }
                misses = reply["misses"].as_u64().unwrap_or(1).clamp(0, count as u64) as usize;
                if end > nbytes {
                    let mut j = job.lock().unwrap();
                    j.bytes = end;
                    j.reused += end - nbytes;
                    index = (end as usize).div_ceil(CHUNK);
                    samples.clear();
                    Book::save_on(&progress, &j)?;
                    continue;
                }
                misses = misses.max(1);
            }
        }
        if nbytes == info.size {
            {
                let mut j = job.lock().unwrap();
                if j.phase != "sending" {
                    continue;
                }
                j.phase = "checking".into()
            }
            let result = timeout(
                Duration::from_secs(3600),
                call(&mut tx, "POST", &format!("{base}/finish"), vec![]),
            )
            .await
            .map_err(fail)??;
            if result["state"] == "cancelled" {
                let mut j = job.lock().unwrap();
                j.phase = "cancelled".into();
                s.book.save(&j)?;
                return Ok(());
            }
            if result["state"] == "paused" {
                job.lock().unwrap().phase = "sending".into();
                approved = false;
                continue;
            }
            let final_status =
                timeout(Duration::from_secs(20), call(&mut tx, "GET", &base, vec![]))
                    .await
                    .map_err(fail)??;
            if result["state"] != "done"
                || final_status["state"] != "done"
                || final_status["committed_bytes"] != info.size
            {
                return Err("상대 PC에서 저장 여부를 확인하세요.".into());
            }
            let mut j = job.lock().unwrap();
            j.phase = "done".into();
            s.book.save(&j)?;
            return Ok(());
        }
        if misses > 0 {
            batch = batch.min(misses)
        }
        if (smart && f.compress) || s.remote.preferences.lock().unwrap().limit > 0 {
            batch = 1;
        }
        let len = (info.size - nbytes).min((CHUNK * batch) as u64) as usize;
        if samples.is_empty() {
            samples.push_back((Instant::now(), nbytes))
        }
        if job.lock().unwrap().phase != "sending" {
            continue;
        }
        let started = Instant::now();
        let reply = timeout(
            Duration::from_secs(240),
            upload(
                &mut tx,
                &format!("{base}/files/1/chunks/{index}"),
                f.clone(),
                nbytes,
                len,
                piped,
                smart && f.compress,
                s.clone(),
            ),
        )
        .await
        .map_err(fail)??;
        if reply["state"] == "cancelled" {
            let mut j = job.lock().unwrap();
            j.phase = "cancelled".into();
            s.book.save(&j)?;
            return Ok(());
        }
        if reply["state"] == "paused" {
            approved = false;
            continue;
        }
        let sum = nbytes + len as u64;
        if reply["committed_bytes"] != sum {
            return Err("수신 확인 크기가 다릅니다.".into());
        }
        #[cfg(test)]
        if info.name == "중단 시험" && index == 0 && !offer.resume {
            return Err("시험용 연결 중단".into());
        }
        #[cfg(test)]
        if info.name == "중단 시험" && index == 0 && offer.resume {
            panic!("이미 확인된 청크 재전송")
        }
        misses = misses.saturating_sub(len.div_ceil(CHUNK));
        index += len.div_ceil(CHUNK);
        batch = next_batch(batch, limit, started.elapsed());
        samples.push_back((Instant::now(), sum));
        while samples.len() > 2 && samples[1].0.elapsed().as_secs() >= 5 {
            samples.pop_front();
        }
        let (then, b) = samples[0];
        let mut j = job.lock().unwrap();
        j.bytes = sum;
        j.saved += reply["saved"].as_u64().unwrap_or(0);
        j.batch_bytes = len;
        j.commit_ms = reply["commit_ms"].as_u64();
        j.ack_ms = started.elapsed().as_millis() as u64;
        j.expires = now() + 7 * 86400;
        j.history
            .push((sum - b) as f64 / then.elapsed().as_secs_f64().max(0.001));
        if j.history.len() > 60 {
            j.history.remove(0);
        }
        Book::save_on(&progress, &j)?;
    }
}
#[cfg(test)]
mod qa;
