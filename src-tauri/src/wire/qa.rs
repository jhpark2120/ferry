use super::*;
use std::{collections::HashMap, fs, path::Path};
fn make(dir: &Path, a: bool) -> State {
    let book = Book(dir.join("jobs.db"));
    crate::comfort::init(&book).unwrap();
    book.setup_identity().unwrap();
    let (me, other) = if a {
        ("127.0.0.1", "127.0.0.2")
    } else {
        ("127.0.0.2", "127.0.0.1")
    };
    let s = Arc::new(AppState {
        book,
        jobs: Mutex::new(vec![]),
        selected: Mutex::new(HashMap::new()),
        remote: Default::default(),
    });
    *s.remote.net.lock().unwrap() = Net {
        scope: me.into(),
        id: me.into(),
        ip: me.into(),
        peers: vec![Device {
            id: other.into(),
            name: "PC".into(),
            ip: other.into(),
            online: true,
            ..Default::default()
        }],
        ..Default::default()
    };
    *s.remote.listener.lock().unwrap() = "수신 대기 중".into();
    s
}
async fn wait(check: impl Fn() -> bool) {
    timeout(Duration::from_secs(150), async {
        while !check() {
            sleep(Duration::from_millis(40)).await
        }
    })
    .await
    .expect("peer timeout")
}
async fn worker(dir: PathBuf, a: bool) {
    let home = dir.join(if a { "A" } else { "B" });
    fs::create_dir_all(&home).unwrap();
    let s = make(&home, a);
    let n = s.remote.net.lock().unwrap().clone();
    let d = n.peers[0].clone();
    let socket = TcpListener::bind(format!("{}:{PORT}", n.ip)).await.unwrap();
    tokio::spawn(listen(socket, s.clone()));
    if a {
        wait(|| dir.join("ready").exists()).await
    }
    begin(s.clone(), d.id.clone(), !a).unwrap();
    if !a {
        fs::write(dir.join("ready"), []).unwrap()
    }
    wait(|| s.remote.pair.lock().unwrap().mode == "compare").await;
    let code = s.remote.pair.lock().unwrap().code.clone();
    assert_eq!(code.len(), 71);
    fs::write(home.join("code"), &code).unwrap();
    wait(|| {
        fs::read_to_string(dir.join(if a { "B/code" } else { "A/code" }))
            .ok()
            .as_ref()
            == Some(&code)
    })
    .await;
    if !a {
        sleep(Duration::from_millis(500)).await;
        assert!(s.book.pin(&n.scope, &d.id).unwrap().is_none())
    }
    s.remote.pair.lock().unwrap().mode = "confirmed".into();
    wait(|| s.remote.pair.lock().unwrap().mode.is_empty()).await;
    assert!(make(&home, a).book.pin(&n.scope, &d.id).unwrap().is_some());
    fs::write(home.join("paired"), []).unwrap();
    wait(|| dir.join(if a { "B/paired" } else { "A/paired" }).exists()).await;
    let bench = std::env::var_os("FERRY_BENCH").is_some();
    let total = if bench { 32 * CHUNK + 345 } else { CHUNK + 345 };
    if std::env::var_os("FERRY_PROBE_TEST").is_some() && a {
        let values = measure(s.clone(), d.id.clone()).await.unwrap();
        assert!(values["up"].as_f64().unwrap() > 0. && values["down"].as_f64().unwrap() > 0.);
        assert!(s.jobs.lock().unwrap().is_empty());
        eprintln!("PROBE {values}");
    }
    let comfort = std::env::var_os("FERRY_COMFORT_TEST").is_some();
    let rounds = if comfort { 6 } else { 3 };
    for round in 0..rounds {
        let length = if round == 0 { CHUNK + 345 } else { total };
        let name = format!("자료{}.bin", round.min(2));
        let path = home.join(&name);
        if a == (round < 2) {
            let mut data = vec![round.min(2) as u8; length];
            if round >= 3 {
                data[length - 1] = 23
            }
            if round == 5 {
                let mut x = 56789u32;
                for v in &mut data {
                    x ^= x << 13;
                    x ^= x >> 17;
                    x ^= x << 5;
                    *v = x as u8;
                }
            }
            fs::write(&path, &data).unwrap();
            let mut j = Job::new(name, data.len() as u64, digest(&data));
            j.received = false;
            let (_, plan) = Plan::scan(vec![path.clone()]).unwrap();
            let stream = plan.stream(j.size).unwrap();
            let shared = outgoing(&s, &n, &d, j, plan).unwrap();
            if comfort && round == 2 {
                s.remote.preferences.lock().unwrap().limit = 2;
            }
            let begin = Instant::now();
            send(s.clone(), n.clone(), d.clone(), stream, shared.clone()).await;
            if comfort && round == 2 {
                assert!(shared.lock().unwrap().saved > 0);
            }
            if round == 3 {
                assert_eq!(
                    shared.lock().unwrap().reused,
                    ((length - 1) / CHUNK * CHUNK) as u64
                );
            }
            if round == 4 {
                assert_eq!(shared.lock().unwrap().reused, length as u64);
            }
            if round == 5 {
                assert!(begin.elapsed() >= Duration::from_millis(1900));
            }
            if bench && round > 0 {
                let elapsed = begin.elapsed().as_secs_f64();
                eprintln!(
                    "BENCH {round}: {elapsed:.3}s {:.2} MiB/s",
                    length as f64 / 1048576. / elapsed
                );
            }
            let j = shared.lock().unwrap();
            assert_eq!(
                j.phase,
                if round == 0 { "declined" } else { "done" },
                "{}",
                j.path
            );
            assert_eq!(fs::read(path).unwrap(), data)
        } else {
            wait(|| s.jobs.lock().unwrap().len() > round).await;
            let j = s.jobs.lock().unwrap()[0].clone();
            if comfort && round >= 2 {
                wait(|| !j.lock().unwrap().running()).await;
                assert_eq!(j.lock().unwrap().phase, "done");
                assert_eq!(fs::read(&path).unwrap(), vec![2u8; length]);
                if round == 3 || round == 4 {
                    let mut expected = vec![2u8; length];
                    expected[length - 1] = 23;
                    assert_eq!(fs::read(home.join("자료2 (1).bin")).unwrap(), expected);
                    assert!(!home.join("자료2 (2).bin").exists());
                }
            } else {
                assert!(!path.exists());
                assert_eq!(j.lock().unwrap().bytes, 0);
                if round == 0 {
                    j.lock().unwrap().step("reject").unwrap()
                } else {
                    crate::comfort::accept(&s, &j, home.clone(), None).unwrap();
                    wait(|| !j.lock().unwrap().running()).await;
                    assert_eq!(fs::read(path).unwrap(), vec![round as u8; length]);
                }
            }
        }
        if comfort && round == 1 && a {
            let key = crate::lab::file_key(lock_dir(&home).unwrap().last().unwrap()).unwrap();
            s.book
                .db()
                .unwrap()
                .execute(
                    "INSERT INTO destinations VALUES(?,?,?,?,?,1)",
                    rusqlite::params![
                        n.scope,
                        d.id,
                        digest(&pin(&s, &n, &d).unwrap()),
                        home.to_str().unwrap(),
                        key
                    ],
                )
                .unwrap();
            s.remote.preferences.lock().unwrap().resume = true;
        }
        fs::write(home.join(round.to_string()), []).unwrap();
        wait(|| {
            dir.join(if a { "B" } else { "A" })
                .join(round.to_string())
                .exists()
        })
        .await;
    }
    // Break the connection after durable receipt but before the sender saves its ACK.
    let tree = home.join("중단 시험");
    let data = vec![51; CHUNK + 113];
    if a {
        fs::create_dir_all(tree.join("하위/빈 폴더")).unwrap();
        fs::write(tree.join("하위/자료.bin"), &data).unwrap();
        fs::write(tree.join("비어있음"), []).unwrap();
        let (pick, plan) = Plan::scan(vec![tree.clone()]).unwrap();
        let stream = plan.stream(pick.size).unwrap();
        let mut j = Job::new(pick.name, pick.size, stream.sha.clone());
        j.files = pick.files;
        j.folders = pick.folders;
        let job = outgoing(&s, &n, &d, j, plan).unwrap();
        send(s.clone(), n.clone(), d.clone(), stream, job.clone()).await;
        assert_eq!(job.lock().unwrap().phase, "disconnected");
        assert_eq!(job.lock().unwrap().bytes, 0);
        wait(|| dir.join("B/reload").exists()).await;
        let restored = if comfort {
            assert!(job.lock().unwrap().retry_at > 0);
            wait(|| job.lock().unwrap().retry_at <= now()).await;
            crate::queue::due(&s).unwrap()
        } else {
            *s.jobs.lock().unwrap() = s.book.load().unwrap();
            s.jobs.lock().unwrap()[0].clone()
        };
        retry(s.clone(), restored.clone()).await.unwrap();
        wait(|| !restored.lock().unwrap().running()).await;
        assert_eq!(restored.lock().unwrap().phase, "done");
        fs::write(home.join("complete"), []).unwrap();
    } else {
        wait(|| s.jobs.lock().unwrap().len() == rounds + 1).await;
        let job = s.jobs.lock().unwrap()[0].clone();
        {
            let mut j = job.lock().unwrap();
            assert_eq!((j.files, j.folders), (2, 3));
            j.checkpoint.root = home.clone();
            s.selected
                .lock()
                .unwrap()
                .insert(j.id.clone(), home.clone());
            j.step("accept").unwrap();
        }
        wait(|| job.lock().unwrap().phase == "disconnected").await;
        assert_eq!(job.lock().unwrap().bytes, CHUNK as u64);
        assert!(!tree.exists());
        *s.jobs.lock().unwrap() = s.book.load().unwrap();
        fs::write(home.join("reload"), []).unwrap();
        wait(|| dir.join("A/complete").exists()).await;
        assert!(tree.join("하위/빈 폴더").is_dir());
        assert_eq!(fs::read(tree.join("하위/자료.bin")).unwrap(), data);
        assert_eq!(fs::metadata(tree.join("비어있음")).unwrap().len(), 0);
    }
    if comfort {
        if a {
            wait(|| dir.join("B/synced").exists()).await;
            for (name, tail) in [("Sync", 0), ("Sync (1)", 1)] {
                let mut data = vec![53; CHUNK + 1];
                data[CHUNK] = tail;
                assert_eq!(fs::read(home.join(name).join("data.bin")).unwrap(), data);
            }
        } else {
            let src = home.join("Sync");
            fs::create_dir(&src).unwrap();
            crate::smart::exercise_watch(&s, src).await;
            fs::write(home.join("synced"), []).unwrap();
        }
    }
    s.book.remove(&n.scope, &d.id).unwrap();
    assert!(pin(&s, &n, &d).is_err());
}
#[test]
fn two_processes() {
    if let Some(dir) = std::env::var_os("FERRY_TEST_DIR") {
        tokio::runtime::Runtime::new().unwrap().block_on(worker(
            PathBuf::from(dir),
            std::env::var("FERRY_ROLE").unwrap() == "A",
        ));
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let mut children = ["B", "A"].map(|role| {
        std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "wire::qa::two_processes", "--nocapture"])
            .env("FERRY_TEST_DIR", root.path())
            .env("FERRY_ROLE", role)
            .spawn()
            .unwrap()
    });
    let results = children.each_mut().map(|p| p.wait().unwrap().success());
    assert_eq!(results, [true, true]);
}
#[test]
fn no_offer_before_approval() {
    let root = tempfile::tempdir().unwrap();
    let s = make(root.path(), true);
    let d = s.remote.net.lock().unwrap().peers[0].clone();
    let scope = s.remote.net.lock().unwrap().scope.clone();
    s.book.trust(&scope, &d.id, b"test-qa").unwrap();
    let mut session = Session {
        job: None,
        sink: None,
        previous: Default::default(),
        last: Instant::now(),
    };
    let j = Job::new("test".into(), 0, digest(&[]));
    let path = format!("/v1/transfers/{}/finish", j.id);
    let payload = serde_json::to_vec(&Offer {
        id: j.id,
        name: j.name,
        size: j.size,
        hash: j.hash,
        entries: None,
        resume: false,
    })
    .unwrap();
    session
        .process(&s, &d, "POST", "/v1/transfers", payload.into(), "")
        .unwrap();
    assert!(session
        .process(&s, &d, "POST", &path, Bytes::new(), "")
        .is_err());
    assert!(!root.path().join("test").exists());
    assert!(session.sink.is_none())
}
#[tokio::test]
async fn changed_cert_is_rejected() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let x = make(a.path(), true);
    let y = make(b.path(), false);
    let connect = |server: Book,
                   client: Book,
                   serverpin: Option<Vec<u8>>,
                   clientpin: Option<Vec<u8>>| async move {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let c = TcpStream::connect(l.local_addr().unwrap()).await.unwrap();
        let (mut s, _) = l.accept().await.unwrap();
        tokio::join!(
            async {
                let _ = s.read_u8().await.unwrap();
                identity::connect(s, server, "b".into(), serverpin, true).await
            },
            identity::connect(c, client, "a".into(), clientpin, false)
        )
    };
    let (s, c) = connect(y.book.clone(), x.book.clone(), None, None).await;
    let (_, a_leaf, code) = s.unwrap();
    let (_, b_leaf, other) = c.unwrap();
    assert_eq!(code, other);
    let z = tempfile::tempdir().unwrap();
    let replacement = make(z.path(), false);
    let (_, wrong) = connect(
        replacement.book.clone(),
        x.book.clone(),
        Some(a_leaf),
        Some(b_leaf),
    )
    .await;
    assert!(wrong.is_err());
}
#[tokio::test]
#[ignore]
async fn actual_tailnet() {
    let net = tailscale::network().await;
    assert!(!net.scope.is_empty());
    assert!(!net.peers.is_empty());
    for d in net.peers {
        tailscale::who(&d.ip, &d.id).await.unwrap();
    }
}
#[test]
fn resume_checks_identity_manifest_expiry_and_revocation() {
    let home = tempfile::tempdir().unwrap();
    let s = make(home.path(), true);
    let n = s.remote.net.lock().unwrap().clone();
    let d = n.peers[0].clone();
    s.book.trust(&n.scope, &d.id, b"qa-peer").unwrap();
    let mut offer = Offer {
        id: uuid::Uuid::new_v4().to_string(),
        name: "root".into(),
        size: 0,
        hash: digest(&[]),
        entries: Some(vec![]),
        resume: false,
    };
    let call = |o: &Offer| {
        let mut session = Session {
            job: None,
            sink: None,
            previous: Default::default(),
            last: Instant::now(),
        };
        session.process(
            &s,
            &d,
            "POST",
            "/v1/transfers",
            serde_json::to_vec(o).unwrap().into(),
            "",
        )
    };
    call(&offer).unwrap();
    let job = s.jobs.lock().unwrap()[0].clone();
    {
        let mut j = job.lock().unwrap();
        j.checkpoint.root = home.path().into();
        j.phase = "disconnected".into();
        s.book.save(&j).unwrap();
    }
    offer.resume = true;
    offer.entries = None;
    assert!(call(&offer).is_err());
    offer.entries = Some(vec![]);
    s.book.remove(&n.scope, &d.id).unwrap();
    s.book.trust(&n.scope, &d.id, b"new").unwrap();
    assert!(call(&offer).is_err());
    s.book.remove(&n.scope, &d.id).unwrap();
    s.book.trust(&n.scope, &d.id, b"qa-peer").unwrap();
    job.lock().unwrap().expires = now();
    assert!(call(&offer).is_err());
    assert_eq!(job.lock().unwrap().phase, "expired");
    {
        let mut j = job.lock().unwrap();
        j.phase = "disconnected".into();
        j.expires = now() + 12;
    }
    revoke(&s, &n, &d).unwrap();
    assert_eq!(job.lock().unwrap().phase, "cancelled");
    s.book.trust(&n.scope, &d.id, b"qa-peer").unwrap();
    call(&offer).unwrap(); // only a terminal state may be queried
    assert_eq!(job.lock().unwrap().phase, "cancelled");
}
#[test]
fn adaptive_windows_and_legacy_limit() {
    assert_eq!(next_batch(1, 1, Duration::from_millis(50)), 1);
    assert_eq!(next_batch(1, 8, Duration::from_millis(500)), 2);
    assert_eq!(next_batch(8, 8, Duration::from_millis(500)), 8);
    assert_eq!(next_batch(8, 8, Duration::from_secs(2)), 4);
    assert_eq!(next_batch(1, 8, Duration::from_secs(5)), 1);
    assert_eq!(next_batch(2, 8, Duration::from_secs(1)), 2);
}
#[test]
fn grouped_ack_resume_and_bad_tail() {
    let t = tempfile::tempdir().unwrap();
    let book = Book(t.path().join("group.db"));
    let mut bytes = vec![12; CHUNK * 2 + 77];
    bytes[CHUNK] = 14;
    let mut j = Job::new("saved".into(), bytes.len() as u64, digest(&bytes));
    j.step("accept").unwrap();
    j.binding = "test".into();
    let job = Arc::new(Mutex::new(j));
    let mut sink = Sink::start(t.path().into(), job.clone(), book.clone()).unwrap();
    let head = &bytes[..CHUNK * 2];
    let sha = head.chunks(CHUNK).map(digest).collect::<Vec<_>>().join(",");
    assert!(sink
        .put(
            0,
            head,
            &format!("{},{}", digest(&head[..CHUNK]), digest(b"bad"))
        )
        .is_err());
    assert!(sink.put(0, head, &digest(head)).is_err());
    assert_eq!(job.lock().unwrap().bytes, 0);
    for _ in 0..2 {
        assert_eq!(sink.put(0, head, &sha).unwrap(), head.len() as u64)
    }
    drop(sink);
    let j = book.load().unwrap()[0].clone();
    {
        let mut x = j.lock().unwrap();
        assert_eq!(x.phase, "disconnected");
        x.phase = "reconnecting".into()
    }
    let mut recovered = Sink::start(t.path().into(), j.clone(), book).unwrap();
    assert_eq!(j.lock().unwrap().bytes, head.len() as u64);
    let tail = &bytes[head.len()..];
    assert!(recovered.put(1, tail, &digest(tail)).is_err());
    recovered.put(2, tail, &digest(tail)).unwrap();
    recovered.finish().unwrap();
    assert_eq!(fs::read(t.path().join("saved")).unwrap(), bytes);
}
