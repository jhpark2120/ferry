//! Paired, fixed-size diagnostic. Never reads files or accepts a destination path.
use super::*;
const SIZE: usize = 8 * 1024 * 1024;
pub(super) async fn respond(s: &State, d: &Device, r: Request<Incoming>) -> R<Bytes> {
    let (expected, reply) = match (r.method().as_str(), r.uri().path()) {
        ("GET", "/v1/probe/ping") => (0, 0),
        ("PUT", "/v1/probe/send") => (SIZE, 0),
        ("GET", "/v1/probe/receive") => (0, SIZE),
        _ => return Err("잘못된 진단 요청".into()),
    };
    s.remote.rate(&format!("probe:{}", d.id), 9)?;
    let mut body = Limited::new(r.into_body(), expected);
    let mut count = 0;
    while let Some(frame) = body.frame().await {
        if let Ok(data) = frame.map_err(fail)?.into_data() {
            if data.iter().any(|&v| v != 0) {
                return Err("진단 데이터 오류".into());
            }
            count += data.len()
        }
    }
    if expected != count || s.remote.off() {
        return Err("진단 길이 오류".into());
    }
    Ok(Bytes::from(vec![0; reply]))
}
pub async fn measure(s: State, id: String) -> R<serde_json::Value> {
    let (n, d) = lookup(&s, &id)?;
    let cert = pin(&s, &n, &d)?;
    if !d.online {
        return Err("상대 PC가 오프라인입니다.".into());
    }
    verify(&s, &n, &d).await?;
    let tls = transfer_channel(&s, &n, &d, &cert).await?;
    let (mut tx, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
        .await
        .map_err(fail)?;
    tokio::spawn(conn);
    let mut values = vec![];
    for (step, len, expected) in [("ping", 0, 0), ("send", SIZE, 0), ("receive", 0, SIZE)] {
        if !trusted(&s, &n, &d, &cert) {
            return Err("페어링 해제".into());
        }
        let req = Request::builder()
            .method(if len == 0 { "GET" } else { "PUT" })
            .uri(format!("/v1/probe/{step}"))
            .header("Host", "localhost")
            .header("Content-Length", len)
            .body(Full::new(Bytes::from(vec![0; len])))
            .map_err(fail)?;
        let now = Instant::now();
        let res = tx.send_request(req).await.map_err(fail)?;
        if !res.status().is_success() {
            return Err("양쪽 앱이 1.1 이상인지 확인하고 1분 후 다시 시도하세요.".into());
        }
        let mut body = Limited::new(res.into_body(), expected);
        let mut count = 0;
        while let Some(frame) = body.frame().await {
            if let Ok(data) = frame.map_err(fail)?.into_data() {
                count += data.len()
            }
        }
        if count != expected {
            return Err("진단 데이터 부족".into());
        }
        let seconds = now.elapsed().as_secs_f64().max(0.000001);
        values.push(if step == "ping" {
            seconds * 1000.0
        } else {
            SIZE as f64 * 8.0 / seconds / 1e6
        });
    }
    s.remote
        .refresh
        .store(true, std::sync::atomic::Ordering::Relaxed);
    Ok(serde_json::json!({"ping":values[0],"up":values[1],"down":values[2]}))
}
