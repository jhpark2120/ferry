use serde::Serialize;
use serde_json::Value;
use std::{path::PathBuf, time::Duration};
#[derive(Default, Serialize, Debug, Clone)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub ip: String,
    pub os: String,
    pub online: bool,
    pub ready: bool,
    pub route: String,
}
#[derive(Default, Serialize, Debug, Clone)]
pub struct Net {
    pub id: String,
    pub scope: String,
    pub name: String,
    pub ip: String,
    pub status: String,
    pub detail: String,
    pub peers: Vec<Device>,
}
fn err(status: &str, detail: &str) -> Net {
    Net {
        status: status.into(),
        detail: detail.into(),
        ..Default::default()
    }
}
fn route(v: &Value) -> &'static str {
    let present = |key: &str| v[key].as_str().is_some_and(|s| !s.is_empty());
    if v["Online"] != true {
        "오프라인"
    } else if v["Active"] != true {
        "경로 확인 대기"
    } else if present("CurAddr") {
        "직접 연결"
    } else if present("PeerRelay") {
        "피어 중계"
    } else if present("Relay") {
        "DERP 중계"
    } else {
        "경로 미확인"
    }
}
fn device(v: &Value) -> Option<Device> {
    let id = v.get("ID")?.as_str()?.trim();
    let ip = v
        .get("TailscaleIPs")?
        .as_array()?
        .iter()
        .filter_map(|x| x.as_str()?.parse::<std::net::IpAddr>().ok())
        .min_by_key(|a| !a.is_ipv4())?;
    if id.is_empty() {
        return None;
    }
    Some(Device {
        id: format!("ts:{id}"),
        name: v["HostName"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("이름 미확인")
            .chars()
            .take(96)
            .collect(),
        ip: ip.to_string(),
        os: v["OS"].as_str().unwrap_or("OS 미확인").into(),
        online: v["Online"].as_bool() == Some(true),
        ready: false,
        route: route(v).into(),
    })
}
pub fn parse(b: &[u8]) -> Net {
    let Ok(v) = serde_json::from_slice::<Value>(b) else {
        return err("상태 확인 실패", "CLI 응답을 읽을 수 없습니다.");
    };
    match v["BackendState"].as_str().unwrap_or("") {
        "Running" => {}
        "NeedsLogin" | "NoState" => {
            return err("로그인 필요", "Tailscale 앱에서 계정을 확인하세요.")
        }
        "NeedsMachineAuth" => return err("승인 필요", "관리자의 기기 승인이 필요합니다."),
        "Starting" => return err("연결 중", "연결 상태를 확인하고 있습니다."),
        "Stopped" => return err("연결 끊김", "Tailscale 앱에서 다시 연결하세요."),
        _ => return err("상태 확인 실패", "Tailscale의 상태 값과 버전을 확인하세요."),
    }
    let Some(me) = device(&v["Self"]) else {
        return err("상태 확인 실패", "내 기기의 신원 또는 IP가 없습니다.");
    };
    let suffix = v["CurrentTailnet"]["MagicDNSSuffix"]
        .as_str()
        .unwrap_or_default()
        .trim_end_matches('.');
    let same = |x: &Value| {
        !suffix.is_empty()
            && x["DNSName"]
                .as_str()
                .is_some_and(|n| n.trim_end_matches('.').ends_with(&format!(".{suffix}")))
    };
    let scope = if same(&v["Self"]) {
        format!("{}@{}", me.id, suffix)
    } else {
        String::new()
    };
    let mut peers: Vec<_> = v["Peer"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.values())
        .filter(|x| scope.is_empty() || same(x))
        .filter_map(device)
        .filter(|d| d.id != me.id)
        .collect();
    peers.sort_by_key(|d| (!d.online, d.name.clone()));
    Net {
        id: me.id,
        scope,
        status: "연결됨".into(),
        name: me.name,
        ip: me.ip,
        detail: format!("CLI 응답 정상 · 표시 가능한 기기 {}대", peers.len()),
        peers,
    }
}

pub async fn network() -> Net {
    let exe = PathBuf::from(
        std::env::var_os("ProgramFiles").unwrap_or_else(|| "C:\\Program Files".into()),
    )
    .join("Tailscale")
    .join("tailscale.exe");
    if !exe.is_file() {
        return err(
            "미설치",
            "기본 설치 위치에서 Tailscale을 찾지 못했습니다. 설치 위치를 확인하세요.",
        );
    }
    let mut command = tokio::process::Command::new(exe);
    command
        .args(["status", "--json"])
        .kill_on_drop(true)
        .creation_flags(0x08000000);
    match tokio::time::timeout(Duration::from_secs(5), command.output()).await {
        Ok(Ok(out)) if out.status.success() => parse(&out.stdout),
        Ok(Ok(out)) => {
            let s = String::from_utf8_lossy(&out.stderr).to_lowercase();
            if s.contains("not running") || s.contains("service is stopped") {
                err("서비스 중지", "Tailscale 서비스 상태를 확인하세요.")
            } else {
                err(
                    "상태 확인 실패",
                    "CLI 실행에 실패했습니다. 서비스와 로그인 상태를 확인하세요.",
                )
            }
        }
        Ok(Err(_)) => err("상태 확인 실패", "CLI 실행 권한을 확인하세요."),
        Err(_) => err(
            "상태 확인 실패",
            "Tailscale이 5초 안에 응답하지 않았습니다.",
        ),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn states() {
        for (k, s) in [
            ("NeedsLogin", "로그인 필요"),
            ("Stopped", "연결 끊김"),
            ("Starting", "연결 중"),
            ("Unknown", "상태 확인 실패"),
            ("Running", "상태 확인 실패"),
        ] {
            assert_eq!(
                parse(serde_json::json!({"BackendState":k}).to_string().as_bytes()).status,
                s
            )
        }
        assert_eq!(parse(b"bad").status, "상태 확인 실패")
    }
    #[test]
    fn visible() {
        let n=parse(br#"{"BackendState":"Running","Self":{"ID":"me","TailscaleIPs":["100.1.1.1"]},"Peer":{"x":{"Online":true,"ID":"peer","TailscaleIPs":["fd7a:115c:a1e0::1"],"unknown":1},"z":{}}}"#);
        assert_eq!(n.peers.len(), 1);
        assert!(!n.peers[0].ready)
    }
    #[tokio::test]
    #[ignore]
    async fn actual_cli() {
        let n = network().await;
        println!("{} {}", n.status, n.peers.len());
        assert_eq!(n.status, "연결됨");
    }
}
pub async fn who(ip: &str, peer: &str) -> Result<(), String> {
    let exe = PathBuf::from(
        std::env::var_os("ProgramFiles").unwrap_or_else(|| "C:\\Program Files".into()),
    )
    .join("Tailscale")
    .join("tailscale.exe");
    let res = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::process::Command::new(exe)
            .args(["whois", "--json", ip])
            .kill_on_drop(true)
            .creation_flags(0x08000000)
            .output(),
    )
    .await
    .map_err(crate::model::fail)?
    .map_err(crate::model::fail)?;
    if res.status.success() {
        let v: Value = serde_json::from_slice(&res.stdout).map_err(crate::model::fail)?;
        if v["Node"]["StableID"].as_str() == peer.strip_prefix("ts:") && peer.starts_with("ts:") {
            return Ok(());
        }
    }
    Err("Tailscale 기기 신원 확인 실패".into())
}
#[test]
fn route_does_not_confuse_home_relay_with_active_path() {
    let mut v = serde_json::json!({"Online":true,"Active":true,"CurAddr":"live","Relay":"home"});
    assert_eq!(route(&v), "직접 연결");
    v["CurAddr"] = "".into();
    assert_eq!(route(&v), "DERP 중계");
    v["PeerRelay"] = "node".into();
    assert_eq!(route(&v), "피어 중계");
    v["Active"] = false.into();
    assert_eq!(route(&v), "경로 확인 대기");
}
