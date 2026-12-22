use crate::model::*;
use rusqlite::{params, OptionalExtension};
use rustls::{
    pki_types::{CertificateDer, PrivatePkcs8KeyDer},
    server::WebPkiClientVerifier,
    ClientConfig, RootCertStore, ServerConfig,
};
use std::{
    ptr::{null, null_mut},
    sync::Arc,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
use tokio_rustls::{TlsAcceptor, TlsConnector, TlsStream};
use windows_sys::Win32::{Foundation::LocalFree, Security::Cryptography::*};
pub type Channel = TlsStream<TcpStream>;
fn dpapi(mut data: Vec<u8>, seal: bool) -> R<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len().try_into().map_err(fail)?,
        pbData: data.as_mut_ptr(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: null_mut(),
    };
    // User-scoped DPAPI. The input lives through the call. Windows owns the returned buffer until LocalFree.
    unsafe {
        let ok = if seal {
            CryptProtectData(
                &input,
                null(),
                null(),
                null_mut(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                null_mut(),
                null(),
                null_mut(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == 0 || output.pbData.is_null() {
            return Err("Windows 사용자 키 보호 오류".into());
        }
        let result = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        Ok(result)
    }
}
#[derive(serde::Serialize, serde::Deserialize)]
struct Key {
    cert: Vec<u8>,
    key: Vec<u8>,
}
impl Book {
    pub fn setup_identity(&self) -> R<()> {
        self.db()?.execute_batch("CREATE TABLE IF NOT EXISTS identity(scope TEXT PRIMARY KEY,blob BLOB NOT NULL); CREATE TABLE IF NOT EXISTS pins(scope TEXT, peer TEXT, blob BLOB NOT NULL,PRIMARY KEY(scope,peer));").map_err(fail)
    }
    fn key(&self, scope: &str) -> R<Key> {
        let db = self.db()?;
        let read = || {
            db.query_row("SELECT blob FROM identity WHERE scope=?", [scope], |r| {
                r.get::<_, Vec<u8>>(0)
            })
            .optional()
            .map_err(fail)
        };
        if read()?.is_none() {
            let k =
                rcgen::generate_simple_self_signed(vec!["ferry.invalid".into()]).map_err(fail)?;
            let key = Key {
                cert: k.cert.der().to_vec(),
                key: k.key_pair.serialize_der(),
            };
            let sealed = dpapi(serde_json::to_vec(&(scope, key)).map_err(fail)?, true)?;
            db.execute(
                "INSERT OR IGNORE INTO identity VALUES(?,?)",
                params![scope, sealed],
            )
            .map_err(fail)?;
        }
        let (owner, key): (String, Key) =
            serde_json::from_slice(&dpapi(read()?.ok_or("키 없음")?, false)?).map_err(fail)?;
        if owner != scope {
            return Err("내 기기 신원 변경".into());
        }
        Ok(key)
    }
    pub fn pin(&self, scope: &str, id: &str) -> R<Option<Vec<u8>>> {
        let data = self
            .db()?
            .query_row(
                "SELECT blob FROM pins WHERE scope=? AND peer=?",
                [scope, id],
                |r| r.get::<_, Vec<u8>>(0),
            )
            .optional()
            .map_err(fail)?;
        let Some(blob) = data else { return Ok(None) };
        let (owner, peer, cert): (String, String, Vec<u8>) =
            serde_json::from_slice(&dpapi(blob, false)?).map_err(fail)?;
        if owner != scope || peer != id {
            return Err("등록 정보 오류".into());
        }
        Ok(Some(cert))
    }
    pub fn trust(&self, scope: &str, id: &str, cert: &[u8]) -> R<()> {
        let sealed = dpapi(serde_json::to_vec(&(scope, id, cert)).map_err(fail)?, true)?;
        self.db()?
            .execute("INSERT INTO pins VALUES(?,?,?)", params![scope, id, sealed])
            .map_err(fail)?;
        Ok(())
    }
    pub fn remove(&self, scope: &str, id: &str) -> R<()> {
        self.db()?
            .execute("DELETE FROM pins WHERE scope=? AND peer=?", [scope, id])
            .map_err(fail)?;
        Ok(())
    }
}
// The first byte chooses registration or transfer. Only registration exchanges
// public certificates over the authenticated Tailnet before the mTLS handshake.
pub async fn connect(
    mut socket: TcpStream,
    book: Book,
    scope: String,
    expected: Option<Vec<u8>>,
    server: bool,
) -> R<(Channel, Vec<u8>, String)> {
    let key = tokio::task::spawn_blocking(move || book.key(&scope))
        .await
        .map_err(fail)??;
    let pairing = expected.is_none();
    if !server {
        socket
            .write_u8(if pairing { 1 } else { 2 })
            .await
            .map_err(fail)?;
    }
    let peer = if let Some(cert) = expected {
        cert
    } else {
        socket
            .write_u16(key.cert.len() as u16)
            .await
            .map_err(fail)?;
        socket.write_all(&key.cert).await.map_err(fail)?;
        let size = socket.read_u16().await.map_err(fail)? as usize;
        if !(128..=4096).contains(&size) {
            return Err("잘못된 인증서 길이".into());
        }
        let mut cert = vec![0; size];
        socket.read_exact(&mut cert).await.map_err(fail)?;
        cert
    };
    if key.cert == peer {
        return Err("내 인증서와 동일합니다.".into());
    }
    let mut roots = RootCertStore::empty();
    roots
        .add(CertificateDer::from(peer.clone()))
        .map_err(fail)?;
    let chain = vec![CertificateDer::from(key.cert)];
    let private = PrivatePkcs8KeyDer::from(key.key).into();
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let versions = &[&rustls::version::TLS13];
    let proto = if pairing {
        b"filepair/1".to_vec()
    } else {
        b"filetransfer/2".to_vec()
    };
    let tls: Channel = if server {
        let verifier =
            WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider.clone())
                .build()
                .map_err(fail)?;
        let mut cfg = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(versions)
            .map_err(fail)?
            .with_client_cert_verifier(verifier)
            .with_single_cert(chain, private)
            .map_err(fail)?;
        cfg.alpn_protocols = vec![proto.clone()];
        cfg.send_tls13_tickets = 0;
        TlsAcceptor::from(Arc::new(cfg))
            .accept(socket)
            .await
            .map_err(fail)?
            .into()
    } else {
        let mut cfg = ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(versions)
            .map_err(fail)?
            .with_root_certificates(roots)
            .with_client_auth_cert(chain, private)
            .map_err(fail)?;
        cfg.alpn_protocols = vec![proto.clone()];
        cfg.resumption = rustls::client::Resumption::disabled();
        TlsConnector::from(Arc::new(cfg))
            .connect("ferry.invalid".try_into().unwrap(), socket)
            .await
            .map_err(fail)?
            .into()
    };
    let sess = tls.get_ref().1;
    if sess.alpn_protocol() != Some(proto.as_slice())
        || sess
            .peer_certificates()
            .and_then(|c| c.first())
            .map(|x| x.as_ref())
            != Some(&peer[..])
    {
        return Err("기기 인증서 불일치".into());
    }
    let code = if pairing {
        let label = b"EXPORTER-Channel-Binding";
        let raw = match &tls {
            TlsStream::Server(s) => {
                s.get_ref()
                    .1
                    .export_keying_material([0u8; 32], label, Some(&[]))
            }
            TlsStream::Client(c) => {
                c.get_ref()
                    .1
                    .export_keying_material([0u8; 32], label, Some(&[]))
            }
        }
        .map_err(fail)?;
        raw.chunks(4)
            .map(|x| format!("{:08X}", u32::from_be_bytes(x.try_into().unwrap())))
            .collect::<Vec<_>>()
            .join(" ")
    } else {
        String::new()
    };
    Ok((tls, peer, code))
}
