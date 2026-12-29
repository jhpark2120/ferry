import { useEffect, useRef, useState, type ReactNode } from "react";
import { createRoot } from "react-dom/client";
import { listen } from "@tauri-apps/api/event";
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWebview } from "@tauri-apps/api/webview";

import {
  ClipboardPaste,
  Send,
  Inbox,
  Activity,
  History,
  Settings,
  ArrowUpRight,
  ArrowDownLeft,
  ShieldCheck,
  RefreshCw,
  Plus,
  Check,
  ChevronRight,
  FolderOpen,
  Pause,
  Play,
  X,
  Monitor,
  LockKeyhole,
  Clock,
  ArrowRight,
  FilePlus2,
  FlaskConical,
  ArrowDownToLine,
  Sun,
  Moon,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { Progress } from "@/components/ui/progress";
import { DeviceArt, FileArt, FolderArt } from "./art";
import {
  type Net,
  type Job,
  type Device,
  bytes,
  percent,
  active,
  phase,
} from "./types";
import logo from "../icon.svg";
import "./style.css";
import "./app.css";
import "./batch.css";
const demo = import.meta.env.MODE === "concepts";
const design = demo ? await import("./demo") : null;
const nav = [
  ["보내기", Send],
  ["받은 요청", Inbox],
  ["전송 관리", Activity],
  ["전송 기록", History],
  ["설정", Settings],
] as const;
type Item = { path: string; dir: boolean; size: number };
type Picked = {
  entries?: Item[];
  folders?: number;
  files?: number;
  name: string;
  size: number;
  token: string;
};
const waiting: Net = {
  status: "확인 중",
  name: "내 PC",
  ip: "",
  peers: [],
  detail: "",
};
const left = (s: number) =>
  s >= 60
    ? Math.floor(s / 60) + "분 " + Math.floor(s % 60) + "초"
    : Math.ceil(s) + "초";
function IconBtn({
  title,
  onClick,
  children,
}: {
  title: string;
  onClick: () => void;
  children: ReactNode;
}) {
  return (
    <button className="icon" aria-label={title} title={title} onClick={onClick}>
      {children}
    </button>
  );
}
function Contents({ data }: { data: Picked | Job }) {
  const [entries, setEntries] = useState<Item[] | undefined>(
    "entries" in data ? data.entries : undefined,
  );
  const [error, setError] = useState("");
  const [limit, setLimit] = useState(80);
  if (!data.folders) return <p>{bytes(data.size)} · 파일 1개</p>;
  return (
    <details
      className="contents-list"
      onToggle={(e) => {
        if (e.currentTarget.open && !entries && "id" in data)
          invoke<Item[]>("manifest", { id: data.id })
            .then(setEntries)
            .catch(() =>
              setError("목록을 불러오지 못했습니다. 요청을 다시 확인하세요."),
            );
      }}
    >
      <summary>
        {bytes(data.size)} · 파일 {data.files}개 · 폴더 {data.folders}개 · 목록
        보기
      </summary>
      <div>
        {error ||
          (!entries
            ? "목록 불러오는 중…"
            : entries.length === 0
              ? "빈 폴더"
              : entries.slice(0, limit).map((e) => (
                  <div key={e.path}>
                    <span>
                      {e.path}
                      {e.dir ? "/" : ""}
                    </span>
                    <small>{e.dir ? "폴더" : bytes(e.size)}</small>
                  </div>
                )))}
        {entries && limit < entries.length && (
          <button className="link" onClick={() => setLimit(limit + 200)}>
            더 보기 ({limit}/{entries.length})
          </button>
        )}
      </div>
    </details>
  );
}
type Options = {
  send: number;
  receive: number;
  alerts: boolean;
  limit: number;
  resume: boolean;
};
type Prefs = { options: Options; startup: boolean };
function App() {
  type Probe = { ping: number; up: number; down: number };
  const [probing, setProbing] = useState("");
  const [probes, setProbes] = useState<Record<string, Probe>>({});
  async function measure(id: string) {
    if (probing || demo) return;
    setProbing(id);
    setProbes((old) =>
      Object.fromEntries(Object.entries(old).filter(([k]) => k !== id)),
    );
    try {
      const value = await invoke<Probe>("diagnose", { id });
      setProbes((old) => ({ ...old, [id]: value }));
    } catch (err) {
      notify(err);
    } finally {
      setProbing("");
    }
  }
  const [prefs, setPrefs] = useState<Prefs>({
    options: { send: 1, receive: 1, alerts: true, limit: 0, resume: false },
    startup: false,
  });
  const [saving, setSaving] = useState(false);
  async function configure(
    change: { options?: Options; startup?: boolean; test?: boolean } = {},
  ) {
    setSaving(true);
    try {
      if (demo) {
        setPrefs((p) => ({ ...p, ...change }));
        return;
      }
      const saved = await invoke<Prefs>("preferences", change);
      setPrefs(saved);
      if (change.test)
        notify("시험 알림을 요청했습니다. Windows 알림 설정도 확인하세요.");
      if (change.startup !== undefined && saved.startup !== change.startup)
        notify("Windows 시작 앱 설정을 확인하세요.");
    } catch (e) {
      notify(e);
    } finally {
      setSaving(false);
    }
  }
  const [page, setPage] = useState(
    demo
      ? Math.max(
          0,
          ["send", "inbox", "activity"].indexOf(location.hash.slice(1)),
        )
      : Number(localStorage.start || 0),
  );
  const [net, setNet] = useState<Net>(design?.network ?? waiting);
  const [list, setList] = useState<Job[]>(() => design?.examples() ?? []);
  const latest = useRef<Job[]>([]);
  const [selected, select] = useState(demo ? "1" : "");
  const [picked, pick] = useState<Picked>();
  const [drag, setDrag] = useState(false),
    [busy, setBusy] = useState(false),
    [refreshing, refresh] = useState(false);
  const [message, setMessage] = useState(""),
    [filter, setFilter] = useState(0),
    [query, setQuery] = useState("");
  const [req, setReq] = useState(""),
    [jobId, focusJob] = useState(""),
    [time, tick] = useState(Date.now() / 1000);
  const [theme, setTheme] = useState(
    demo
      ? "light"
      : ["light", "dark"].includes(localStorage.theme)
        ? localStorage.theme
        : "auto",
  );
  const [home, setHome] = useState(Number(localStorage.start || 0));
  type Panel = {
    watch?: {
      peer: string;
      name: string;
      root: string;
      note: string;
      active: boolean;
    };
    explorer: boolean;
    net: Net;
    listener: string;
    off: boolean;
    pins: {
      id: string;
      name: string;
      fingerprint: string;
      folder?: string;
      auto: boolean;
    }[];
    pair: {
      token: string;
      peer: string;
      mode: string;
      code: string;
      label: string;
      note: string;
      until: number;
    };
  };
  const [panel, setPanel] = useState<Panel>();
  const [forget, setForget] = useState("");
  const [shortcut, setShortcut] = useState(false);
  const [allow, setAllow] = useState("");
  async function explorer(enabled?: boolean) {
    try {
      setShortcut(
        demo ? !!enabled : await invoke<boolean>("explorer", { enabled }),
      );
    } catch (e) {
      notify(e);
    }
  }
  async function watch(action: string, id: string) {
    setSaving(true);
    try {
      await invoke("watch", {
        action,
        id,
        cert: panel?.pins.find((p) => p.id === id)?.fingerprint ?? "",
      });
      await reload();
    } catch (e) {
      notify(e);
    } finally {
      setSaving(false);
    }
  }
  async function destination(p: Panel["pins"][number], action: string) {
    setSaving(true);
    try {
      await invoke("destination", { id: p.id, cert: p.fingerprint, action });
      setAllow("");
      await reload();
    } catch (e) {
      notify(e);
    } finally {
      setSaving(false);
    }
  }
  useEffect(() => {
    if (!demo) explorer();
  }, []);
  useEffect(() => {
    if (!busy && panel?.explorer) {
      go(0);
      setPanel({ ...panel, explorer: false });
      prepare(false, false, "explorer");
    }
  }, [busy, panel?.explorer]);
  useEffect(() => {
    function paste(e: KeyboardEvent) {
      if (
        page === 0 &&
        !busy &&
        !picked &&
        !demo &&
        e.ctrlKey &&
        e.key.toLowerCase() === "v" &&
        !e.repeat
      ) {
        e.preventDefault();
        prepare(false, false, "clipboard");
      }
    }
    window.addEventListener("keydown", paste);
    return () => window.removeEventListener("keydown", paste);
  }, [busy, page, picked]);
  const pair = panel?.pair;
  const pairNote = useRef("");
  async function reload() {
    const info = await invoke<Panel>("panel");
    setNet(info.net);
    setPanel(info);
    if (info.pair.note && info.pair.note !== pairNote.current)
      notify(info.pair.note);
    pairNote.current = info.pair.note;
  }
  async function handlePair(action: string, id = "") {
    try {
      await invoke("pairing", { action, id });
      await reload();
      setForget("");
    } catch (e) {
      notify(e);
    }
  }
  const folderPicker = useRef<HTMLInputElement>(null);
  const file = useRef<HTMLInputElement>(null);
  const pending = list.filter(
    (j) => j.phase === "pending" && (demo || j.received),
  );
  const request = pending.find((j) => j.id === req) ?? pending[0];
  const transfers = list.filter(active);
  const job = transfers.find((j) => j.id === jobId) ?? transfers[0];
  const queued = list
    .filter((j) => ["queued", "held"].includes(j.phase))
    .sort(
      (a, b) =>
        Number(!!b.priority) - Number(!!a.priority) ||
        (a.position || 0) - (b.position || 0),
    );
  const done = list.filter(
    (j) => !active(j) && !["pending", "queued", "held"].includes(j.phase),
  );
  const peers = net.peers;
  const outgoing = list.filter(
    (j) => j.phase === "pending" && !j.received && !demo,
  );
  const total = transfers.length + queued.length + outgoing.length;
  const target = peers.find((d) => d.id === selected);
  const dark =
    theme === "dark" ||
    (theme === "auto" &&
      window.matchMedia("(prefers-color-scheme:dark)").matches);
  const notify = (e: unknown) => setMessage(String(e));
  function go(n: number) {
    setPage(n);
    setFilter(0);
    setQuery("");
    setMessage("");
    if (demo)
      history.replaceState(
        null,
        "",
        "#" + ["send", "inbox", "activity", "history", "settings"][n],
      );
    document.querySelector("main")?.scrollTo(0, 0);
  }
  async function sync() {
    if (demo) return;
    const updates = await invoke<Job[]>("jobs");
    if (
      updates.some(
        (j) =>
          j.received &&
          j.phase === "pending" &&
          !latest.current.some((x) => x.id === j.id),
      )
    )
      notify("새 파일 요청이 도착했습니다. 받은 요청에서 확인하세요.");
    const recent = updates.find(
      (j) =>
        latest.current.some(
          (x) => x.id === j.id && (active(x) || x.phase === "pending"),
        ) &&
        !active(j) &&
        j.phase !== "pending",
    );
    if (recent?.phase === "done") notify("저장 완료 · " + recent.name);
    else if (recent?.phase === "error") notify("저장 실패 · " + recent.path);
    else if (recent) notify(phase[recent.phase] + " · " + recent.name);
    latest.current = updates;
    setList(updates);
  }
  async function scan() {
    refresh(true);
    try {
      if (demo) {
        await new Promise((r) => setTimeout(r, 450));
      } else {
        await invoke("network");
        await reload();
      }
    } catch (e) {
      notify(e);
    } finally {
      refresh(false);
    }
  }
  useEffect(() => {
    const id = setInterval(() => tick(Date.now() / 1000), 1000);
    if (demo) {
      const move = setInterval(
        () =>
          setList((l) =>
            l.map((j) => {
              if (j.phase !== "sending") return j;
              const v = Math.round(
                (48 + Math.sin(Date.now() / 2000) * 8) * 1e6,
              );
              const n = Math.min(j.bytes + v, j.size);
              return {
                ...j,
                bytes: n,
                phase: n === j.size ? "done" : "sending",
                history: [...j.history.slice(-59), v],
              };
            }),
          ),
        1000,
      );
      return () => {
        clearInterval(id);
        clearInterval(move);
      };
    }
    configure();
    scan();
    sync().catch(notify);
    const timer = setInterval(() => sync().catch(notify), 450),
      clock = setInterval(() => reload().catch(notify), 900);
    const navEvent = listen<number>("tray-nav", ({ payload }) => go(payload));
    const un = getCurrentWebview().onDragDropEvent(({ payload: p }) => {
      setDrag(p.type === "enter" || p.type === "over");
      if (p.type === "drop") {
        go(0);
        if (p.paths.length) prepare(true);
      }
    });
    return () => {
      clearInterval(timer);
      clearInterval(clock);
      clearInterval(id);
      un.then((f) => f());
      navEvent.then((f) => f());
    };
  }, []);
  useEffect(() => {
    if (message) {
      const t = setTimeout(() => setMessage(""), 6000);
      return () => clearTimeout(t);
    }
  }, [message]);
  useEffect(() => {
    if (demo)
      setList((l) =>
        l.map((j) =>
          j.phase === "pending" && j.until <= time
            ? { ...j, phase: "expired" }
            : j,
        ),
      );
  }, [Math.floor(time)]);
  async function prepare(dropEvent: boolean, folder = false, source?: string) {
    setBusy(true);
    try {
      const result = await invoke<Picked | null>("prepare", {
        source,
        dropEvent,
        folder,
      });
      if (result) pick(result);
      else if (dropEvent)
        notify("드롭한 파일을 확인할 수 없습니다. 파일 선택을 이용하세요.");
    } catch (e) {
      notify(e);
    } finally {
      setBusy(false);
    }
  }
  async function choose() {
    if (demo) {
      file.current?.click();
      return;
    }
    await prepare(false);
  }
  function add(selected: FileList | null) {
    const files = Array.from(selected || []);
    if (!files.length) return;
    const root = files[0].webkitRelativePath.split("/")[0];
    if (files.length === 1 && !root) {
      pick({ name: files[0].name, size: files[0].size, token: "" });
      return;
    }
    const entries = files.map((f) => ({
      path: root ? f.webkitRelativePath.slice(root.length + 1) : f.name,
      size: f.size,
      dir: false,
    }));
    pick({
      name: root || "Ferry 파일 모음",
      entries,
      files: files.length,
      folders:
        1 +
        new Set(
          entries.flatMap((e) =>
            e.path
              .split("/")
              .slice(0, -1)
              .map((_, i) =>
                e.path
                  .split("/")
                  .slice(0, i + 1)
                  .join("/"),
              ),
          ),
        ).size,
      size: files.reduce((n, f) => n + f.size, 0),
      token: "",
    });
  }
  async function send() {
    if (!picked || !target?.ready || busy) return;
    setBusy(true);
    try {
      if (design) {
        const j = design.sample(
          crypto.randomUUID(),
          picked.name,
          target.name,
          picked.size / 1048576,
          "pending",
          false,
        );
        setList((l) => [
          {
            ...j,
            entries: picked.entries,
            folders: picked.folders,
            files: picked.files,
          },
          ...l,
        ]);
        setReq(j.id);
      } else {
        const id = await invoke<string>("propose", {
          token: picked.token,
          peer: target.id,
        });
        await sync();
        setReq(id);
      }
      pick(undefined);
      go(demo ? 1 : 2);
    } catch (e) {
      notify(e);
    } finally {
      setBusy(false);
    }
  }
  async function act(j: Job, action: string) {
    try {
      if (design) {
        setList((l) =>
          l.map((x) =>
            x.id !== j.id
              ? x
              : {
                  ...x,
                  phase: (
                    {
                      accept: "sending",
                      reject: "declined",
                      pause: "paused",
                      resume: "sending",
                      cancel: "cancelled",
                    } as Record<string, string>
                  )[action],
                },
          ),
        );
      } else {
        const changed = await invoke<boolean>("control", { id: j.id, action });
        if (!changed) return;
        await sync();
      }
      if (action === "accept" || action === "retry") {
        focusJob(j.id);
        go(2);
      } else if (action === "reject") notify("요청을 거절했습니다.");
    } catch (e) {
      notify(e);
    }
  }
  function status(d: Device) {
    return !d.online
      ? "오프라인"
      : d.ready
        ? demo
          ? "전송 가능"
          : "페어링됨"
        : "페어링 필요";
  }
  function device(d: Device, i: number) {
    return (
      <button
        key={d.id}
        title={d.name + " · " + d.ip + " · " + d.os}
        aria-pressed={selected === d.id}
        className="device"
        onClick={() => select(d.id)}
      >
        <DeviceArt index={i} />
        <span className="grow min-w-0">
          <b>{d.name}</b>
          <small>
            <i className={d.ready ? "live" : d.online ? "idle" : ""} />
            {status(d)}
          </small>
        </span>
        {selected === d.id && <Check size={15} />}
      </button>
    );
  }
  function controls(j: Job) {
    return (
      <div className="flex items-center gap-1">
        {["sending", "paused"].includes(j.phase) && (
          <IconBtn
            title={j.phase === "paused" ? "재개" : "일시정지"}
            onClick={() => act(j, j.phase === "paused" ? "resume" : "pause")}
          >
            {j.phase === "paused" ? <Play /> : <Pause />}
          </IconBtn>
        )}
        {(["sending", "paused", "preparing"].includes(j.phase) ||
          (j.phase === "checking" && j.received)) && (
          <IconBtn title="전송 취소" onClick={() => act(j, "cancel")}>
            <X />
          </IconBtn>
        )}
      </div>
    );
  }
  function resumeRow(j: Job) {
    return (
      <div className="resume-line" key={j.id}>
        <div>
          <strong>
            {j.name} · {percent(j)}%
          </strong>
          <p>
            {j.received
              ? "보낸 PC에서 이어보내기를 누르면 다시 받습니다."
              : "같은 원본과 상대 PC를 확인한 뒤 이어보내세요."}
          </p>
          {j.path && <small>{j.path}</small>}
        </div>
        <div className="flex gap-2">
          {!j.received && (
            <Button onClick={() => act(j, "retry")}>
              <Play />
              이어보내기
            </Button>
          )}
          <Button variant="outline" onClick={() => act(j, "cancel")}>
            {j.received ? "임시 파일 삭제" : "전송 취소"}
          </Button>
        </div>
      </div>
    );
  }
  function line(j: Job) {
    return (
      <div key={j.id} className="line">
        <FileArt name={j.name} />
        <div className="grow min-w-0">
          <b title={j.name}>{j.name}</b>
          <small>
            {bytes(j.size)} <span>·</span>{" "}
            {j.received ? <ArrowDownLeft /> : <ArrowUpRight />}
            {j.peer}
          </small>
        </div>
        {active(j) ? (
          <>
            <div className="row-progress">
              <div>
                {phase[j.phase]} <strong>{percent(j)}%</strong>
              </div>
              <Progress aria-label={j.name} value={percent(j)} />
            </div>
            {controls(j)}
          </>
        ) : (
          <div className={"result " + j.phase}>
            {j.phase === "done" && <Check size={15} />}
            {phase[j.phase]}
          </div>
        )}
      </div>
    );
  }
  const route = peers.find((d) => d.id === job?.peer_id)?.route;
  const speed = job?.phase === "sending" ? job.history.at(-1) || 0 : 0;
  const speedText = speed ? (speed / 1e6).toFixed(1) : "—";
  const dir = (j: Job) => (j.received ? "받기" : "보내기");
  const fallback = (
    <div className="empty">
      <Inbox size={38} />
      <h2>대기 중인 요청이 없습니다</h2>
      <p>
        {demo
          ? "새 요청이 도착하면 여기에서 확인할 수 있습니다."
          : "페어링한 기기에서 보낸 요청이 여기에 표시됩니다."}
      </p>
      <Button onClick={() => go(0)}>보내기 열기</Button>
    </div>
  );
  return (
    <div className={"shell p" + page + (dark ? " dark" : "")} data-demo={demo}>
      <aside>
        <div className="logo">
          <img src={logo} /> <span>Ferry</span>
        </div>
        <nav>
          {nav.slice(0, 4).map(([name, I], i) => (
            <button
              key={i}
              title={name}
              aria-current={page === i ? "page" : undefined}
              onClick={() => go(i)}
            >
              <I />
              <span>{name}</span>
              {(i === 1 ? pending.length : i === 2 ? total : 0) > 0 && (
                <em>{i === 1 ? pending.length : total}</em>
              )}
            </button>
          ))}
        </nav>
        <div className="side-bottom">
          {demo ? (
            <button
              className="demo"
              onClick={() => {
                setList(design!.examples());
                setReq("");
                notify("시안의 예시 데이터를 초기화했습니다.");
              }}
              title="예시 초기화"
            >
              <RefreshCw />
              <span>예시 초기화</span>
            </button>
          ) : (
            <div className="stage">
              <FlaskConical />
              <span title="Ferry 1.2 · 완전히 종료하려면 설정 또는 트레이에서 Ferry 종료를 선택하세요.">
                닫으면 트레이로
              </span>
            </div>
          )}
          <button
            title="설정"
            aria-current={page === 4 ? "page" : undefined}
            onClick={() => go(4)}
          >
            <Settings />
            <span>설정</span>
          </button>
          <div className="me">
            <Monitor />
            <div>
              <b>{net.name || "내 PC"}</b>
              <small>{net.ip || "주소 미확인"}</small>
            </div>
          </div>
        </div>
      </aside>
      <main>
        <header>
          <div className="network" title={net.detail}>
            <i className={net.status === "연결됨" ? "live" : "idle"} />
            Tailscale {net.status}
          </div>
          {demo ? (
            <div className="demo-mark">
              {dark ? "다크" : "라이트"} · 예시 데이터
            </div>
          ) : (
            <span className="lab">
              <LockKeyhole size={14} />
              {panel?.listener || "수신 확인 중"}
            </span>
          )}
          <IconBtn
            title="테마 전환"
            onClick={() => {
              const t = dark ? "light" : "dark";
              setTheme(t);
              if (!demo) localStorage.theme = t;
            }}
          >
            {dark ? <Sun /> : <Moon />}
          </IconBtn>
        </header>
        <div className="body">
          {page === 0 && (
            <>
              <div className="title">
                <h1>파일 보내기</h1>
                <button className="link" onClick={scan}>
                  <RefreshCw className={refreshing ? "spin" : ""} />
                  새로고침
                </button>
              </div>
              <div
                className={"zone" + (drag ? " drag" : "")}
                onDragOver={(e) => {
                  e.preventDefault();
                  setDrag(true);
                }}
                onDragLeave={() => setDrag(false)}
                onDrop={(e) => {
                  e.preventDefault();
                  setDrag(false);
                  if (demo) add(e.dataTransfer.files);
                }}
              >
                <input
                  ref={file}
                  type="file"
                  multiple
                  hidden
                  onChange={(e) => {
                    add(e.target.files);
                    e.target.value = "";
                  }}
                />
                {demo && (
                  <input
                    type="file"
                    multiple
                    hidden
                    ref={folderPicker}
                    {...{ webkitdirectory: "" }}
                    onChange={(e) => {
                      add(e.target.files);
                      e.target.value = "";
                    }}
                  />
                )}
                {picked ? (
                  <>
                    <FileArt name={picked.name} />
                    <h2>{picked.name}</h2>
                    <Contents key={picked.token + picked.name} data={picked} />
                    <div className="flex gap-2">
                      <Button
                        variant="outline"
                        disabled={busy}
                        onClick={() => pick(undefined)}
                      >
                        제거
                      </Button>
                      <Button disabled={!target?.ready || busy} onClick={send}>
                        {busy
                          ? "해시 계산 중"
                          : target?.ready
                            ? !demo &&
                              (transfers.filter((j) => !j.received).length +
                                outgoing.length >=
                                prefs.options.send ||
                                queued.some(
                                  (j) => !j.received && j.phase === "queued",
                                ))
                              ? "대기열에 추가"
                              : "승인 요청 보내기"
                            : "받을 기기 선택"}
                        <ArrowRight />
                      </Button>
                    </div>
                  </>
                ) : (
                  <>
                    <FolderArt />
                    <h2>
                      {busy
                        ? "파일을 확인하고 있습니다"
                        : "파일이나 폴더를 놓으세요"}
                    </h2>
                    <p>
                      {demo
                        ? "선택한 기기로 안전하게 전송합니다"
                        : "Ctrl+V로 파일, 이미지, 텍스트 붙여넣기"}
                    </p>
                    <div className="flex gap-2">
                      <Button onClick={choose} disabled={busy}>
                        <Plus />
                        파일 선택
                      </Button>
                      <Button
                        variant="outline"
                        disabled={busy}
                        onClick={() =>
                          demo
                            ? folderPicker.current?.click()
                            : prepare(false, true)
                        }
                      >
                        <FolderOpen />
                        폴더 선택
                      </Button>
                      <Button
                        disabled={busy}
                        variant="outline"
                        title="복사한 텍스트, 이미지 또는 파일 가져오기 (Ctrl+V)"
                        onClick={() =>
                          demo
                            ? notify("Windows 앱에서 사용할 수 있습니다.")
                            : prepare(false, false, "clipboard")
                        }
                      >
                        <ClipboardPaste />
                        붙여넣기
                      </Button>
                    </div>
                  </>
                )}
              </div>
              <div className="sub">
                <h2>
                  받을 기기 <span>{peers.length}</span>
                </h2>
                {target && (
                  <small>
                    {target.ip} · {target.os}
                    {target.route && " · " + target.route}
                  </small>
                )}
              </div>
              <div className="devices">{peers.map(device)}</div>
              {!demo && (
                <div className="pair-box">
                  {pair?.mode ? (
                    <>
                      <div className="pair-head">
                        <b>{pair.label}</b>
                        <small>
                          {left(Math.max(0, pair.until - time))} 남음
                        </small>
                      </div>
                      {pair.code ? (
                        <>
                          <p>
                            두 PC에서 아래 8개 묶음이 모두 같은지 확인하세요.
                            하나라도 다르면 취소하세요.
                          </p>
                          <code>
                            {pair.code.split(" ").map((part, i) => (
                              <span key={i}>{part}</span>
                            ))}
                          </code>
                        </>
                      ) : (
                        <p>
                          {pair.mode === "listen"
                            ? "다른 PC에서 이 기기를 선택하고 ‘페어링 요청’을 누르세요."
                            : "상대 기기를 확인하고 있습니다."}
                        </p>
                      )}
                      <div className="pair-actions">
                        <Button
                          variant="outline"
                          onClick={() => handlePair("cancel", pair.token)}
                        >
                          취소
                        </Button>
                        {pair.mode === "compare" && (
                          <Button
                            onClick={() => handlePair("confirm", pair.token)}
                          >
                            코드가 일치합니다
                          </Button>
                        )}
                        {pair.mode === "confirmed" && (
                          <small>상대 기기의 확인을 기다립니다.</small>
                        )}
                      </div>
                    </>
                  ) : net.status !== "연결됨" ? (
                    <p>{net.detail || "연결을 확인하고 있습니다."}</p>
                  ) : !target ? (
                    <p>
                      목록에서 상대 기기를 선택하세요. 처음 연결할 때는 두
                      PC에서 서로를 선택합니다.
                    </p>
                  ) : !target.online ? (
                    <p>상대 PC의 Tailscale 연결을 확인하세요.</p>
                  ) : target.ready ? (
                    <p>
                      <ShieldCheck size={16} /> {target.name} · 페어링됨. 파일을
                      보내면 상대 PC에서 수락할 수 있습니다.
                    </p>
                  ) : (
                    <>
                      <p>
                        두 PC에서 서로를 선택한 후 받는 쪽에서 먼저 ‘페어링
                        대기’를 누르세요.
                      </p>
                      <div className="pair-actions">
                        <Button
                          variant="outline"
                          disabled={panel?.listener !== "수신 대기 중"}
                          onClick={() => handlePair("listen", target.id)}
                        >
                          페어링 대기
                        </Button>
                        <Button onClick={() => handlePair("dial", target.id)}>
                          페어링 요청
                        </Button>
                      </div>
                    </>
                  )}
                </div>
              )}
              <div className="sub">
                <h2>진행 중인 전송</h2>
                <button className="link" onClick={() => go(2)}>
                  전송 관리
                  <ChevronRight />
                </button>
              </div>
              {done
                .filter((j) => j.phase === "disconnected")
                .slice(0, 1)
                .map(resumeRow)}
              {job ? (
                <div className="frame">{line(job)}</div>
              ) : (
                <div className="quiet">진행 중인 전송이 없습니다.</div>
              )}
            </>
          )}
          {page === 1 && (
            <>
              <div className="title">
                <h1>
                  받은 요청 <span>{pending.length}</span>
                </h1>
                <div className="secure">
                  <ShieldCheck />
                  {panel?.pins.some((p) => p.auto)
                    ? "기기별 승인"
                    : "건별 승인"}
                </div>
              </div>
              {request ? (
                <div className="inbox">
                  <section className="requests">
                    {pending.map((j) => (
                      <button
                        key={j.id}
                        aria-pressed={request.id === j.id}
                        onClick={() => setReq(j.id)}
                      >
                        <span>
                          <Monitor />
                          {j.peer}
                        </span>
                        <b>{j.name}</b>
                        <small>{bytes(j.size)} · 수락 대기</small>
                      </button>
                    ))}
                  </section>
                  <section className="letter">
                    <div className="lettertop">
                      <strong>
                        <ArrowDownToLine size={17} />
                        수신 요청
                      </strong>
                      <small>
                        <Clock />
                        {left(Math.max(0, request.until - time))} 남음
                      </small>
                    </div>
                    <div className="envelope">
                      <FileArt name={request.name} />
                    </div>
                    <h2 title={request.name}>{request.name}</h2>
                    <Contents key={request.id} data={request} />
                    <div className="details">
                      <div>
                        보낸 기기<b>{request.peer}</b>
                      </div>
                      <div>
                        저장 위치
                        <b>
                          <FolderOpen />
                          {demo ? request.path : "수락 시 폴더 선택"}
                        </b>
                      </div>
                      <div>
                        같은 이름의 파일<b>이름 변경 후 저장</b>
                      </div>
                    </div>
                    <div className="actions">
                      <Button
                        variant="outline"
                        onClick={() => act(request, "reject")}
                      >
                        거절
                      </Button>
                      <Button onClick={() => act(request, "accept")}>
                        <Check />
                        수락하고 저장
                      </Button>
                    </div>
                  </section>
                </div>
              ) : (
                fallback
              )}
            </>
          )}
          {page === 2 && (
            <>
              <div className="title">
                <h1>전송 관리</h1>
                <Button onClick={() => go(0)}>
                  <FilePlus2 />새 전송
                </Button>
              </div>
              {done.filter((j) => j.phase === "disconnected").map(resumeRow)}
              {queued.length > 0 && (
                <>
                  <div className="sub">
                    <h2>
                      대기열 <span>{queued.length}</span>
                    </h2>
                    <small>우선 작업부터 등록 순서대로 시작합니다</small>
                  </div>
                  {queued.map((j) => (
                    <section key={j.id} className="resume-line">
                      <div>
                        <strong>{j.name}</strong>
                        <p>
                          {dir(j)} · {j.peer} · {bytes(j.size)} ·{" "}
                          {phase[j.phase]}
                        </p>
                      </div>
                      <div className="flex gap-2">
                        {j.phase === "held" ? (
                          <Button onClick={() => act(j, "release")}>
                            다시 대기
                          </Button>
                        ) : (
                          <Button
                            aria-pressed={!!j.priority}
                            variant={j.priority ? "default" : "outline"}
                            onClick={() => act(j, "priority")}
                          >
                            {j.priority ? "우선 해제" : "우선 전송"}
                          </Button>
                        )}
                        <Button
                          variant="outline"
                          onClick={() => act(j, "cancel")}
                        >
                          취소
                        </Button>
                      </div>
                    </section>
                  ))}
                </>
              )}
              {outgoing.map((outgoing) => (
                <section key={outgoing.id} className="frame">
                  {line(outgoing)}
                  <div className="waiting">
                    <p>
                      상대 PC의 수락을 기다립니다.{" "}
                      {left(Math.max(0, outgoing.until - time))} 남음
                    </p>
                    <Button
                      variant="outline"
                      onClick={() => act(outgoing, "cancel")}
                    >
                      요청 취소
                    </Button>
                  </div>
                </section>
              ))}
              {job ? (
                <section className="monitor">
                  <div className="monitor-top">
                    <FileArt name={job.name} />
                    <div className="grow min-w-0">
                      <h2>{job.name}</h2>
                      <small>
                        {job.peer}
                        <ArrowRight />
                        {dir(job)} · {phase[job.phase]}
                        {route && " · " + route}
                      </small>
                    </div>
                    {controls(job)}
                  </div>
                  {!demo && !!job.batch_bytes && (
                    <div
                      className="throughput"
                      title="최근 확인된 묶음 기준입니다. 확인 시간에는 원본 읽기, 네트워크, 수신 검증과 저장이 포함됩니다."
                    >
                      <span>
                        최근 묶음 <b>{bytes(job.batch_bytes)}</b>
                      </span>
                      {!job.received && !!job.ack_ms && (
                        <span>
                          확인까지 <b>{job.ack_ms} ms</b>
                        </span>
                      )}
                      {job.commit_ms != null && (
                        <span>
                          수신 검증·저장 <b>{job.commit_ms} ms</b>
                        </span>
                      )}
                      {speed > 0 && (
                        <span>
                          전송률 <b>{((speed * 8) / 1e6).toFixed(1)} Mbps</b>
                        </span>
                      )}
                    </div>
                  )}
                  <div className="chart-title">
                    <strong>
                      {speedText}
                      <small>MB/s</small>
                    </strong>
                    <div>
                      <small>남은 시간</small>
                      <b>
                        {speed
                          ? left((job.size - job.bytes) / speed)
                          : "계산 중"}
                      </b>
                    </div>
                  </div>
                  <Chart values={job.history} />
                  <Progress value={percent(job)} aria-label="전체 진행률" />
                  <div className="chart-bottom">
                    <b>{percent(job)}%</b>
                    <small>
                      {bytes(job.bytes)} / {bytes(job.size)}
                    </small>
                  </div>
                </section>
              ) : (
                !outgoing.length &&
                !queued.length && (
                  <div className="quiet">현재 진행 중인 전송이 없습니다.</div>
                )
              )}
              <div className="sub">
                <h2>전송 목록</h2>
                <select
                  aria-label="전송 필터"
                  value={filter}
                  onChange={(e) => setFilter(+e.target.value)}
                >
                  <option value={0}>전체</option>
                  <option value={1}>진행 중</option>
                  <option value={2}>완료</option>
                </select>
              </div>
              <div className="table">
                {[...transfers, ...done]
                  .filter(
                    (j) =>
                      !filter ||
                      (filter === 1 ? active(j) : j.phase === "done"),
                  )
                  .map((j) => (
                    <div className="tr" key={j.id}>
                      <FileArt name={j.name} />
                      <button
                        onClick={() => (active(j) ? focusJob(j.id) : go(3))}
                      >
                        {j.name}
                      </button>
                      <span>{dir(j)}</span>
                      <span>{bytes(j.size)}</span>
                      <span className={j.phase}>
                        {active(j) ? percent(j) + "%" : phase[j.phase]}
                      </span>
                    </div>
                  ))}
              </div>
            </>
          )}
          {page === 3 && (
            <>
              <div className="title">
                <h1>전송 기록</h1>
                <input
                  className="search"
                  aria-label="검색"
                  placeholder="파일명 또는 기기 검색"
                  value={query}
                  onChange={(e) => setQuery(e.target.value)}
                />
              </div>
              {done
                .filter((j) =>
                  (j.name + j.peer).toLowerCase().includes(query.toLowerCase()),
                )
                .map((j) => (
                  <section key={j.id} className="record">
                    {line(j)}
                    {j.phase === "disconnected" && resumeRow(j)}
                    {j.path && ["done", "error"].includes(j.phase) && (
                      <p>{j.path}</p>
                    )}
                    {!!(j.reused || j.saved) && (
                      <p>
                        {[
                          j.reused
                            ? "기존 데이터 재사용 " + bytes(j.reused)
                            : "",
                          j.saved ? "압축 절감 " + bytes(j.saved) : "",
                        ]
                          .filter(Boolean)
                          .join(" · ")}
                      </p>
                    )}
                    {j.hash && <small>SHA-256 · {j.hash}</small>}
                  </section>
                ))}
              {!done.length && (
                <div className="quiet">완료한 작업이 없습니다.</div>
              )}
            </>
          )}
          {page === 4 && (
            <>
              <div className="title">
                <h1>설정</h1>
              </div>
              <section className="prefs">
                <h2>화면</h2>
                <label>
                  시작 화면
                  <select
                    value={home}
                    onChange={(e) => {
                      setHome(+e.target.value);
                      if (!demo) localStorage.start = e.target.value;
                    }}
                  >
                    {nav.slice(0, 3).map(([s], i) => (
                      <option key={s} value={i}>
                        {s}
                      </option>
                    ))}
                  </select>
                </label>
                <label>
                  테마
                  <select
                    value={theme}
                    onChange={(e) => {
                      setTheme(e.target.value);
                      if (!demo) localStorage.theme = e.target.value;
                    }}
                  >
                    <option value="auto">시스템 설정</option>
                    <option value="light">밝게</option>
                    <option value="dark">어둡게</option>
                  </select>
                </label>
                <h2>빠른 전송</h2>
                <label>
                  탐색기 보내기에 Ferry 추가
                  <input
                    className="os-toggle"
                    role="switch"
                    type="checkbox"
                    checked={shortcut}
                    onChange={(e) => explorer(e.target.checked)}
                  />
                </label>
                <p>
                  우클릭 → 추가 옵션 표시 → 보내기 → Ferry를 선택하세요. 앱을
                  옮기거나 제거하기 전에 꺼 주세요.
                </p>
                <label>
                  연결 복구 시 자동 이어받기
                  <input
                    className="os-toggle"
                    role="switch"
                    type="checkbox"
                    checked={prefs.options.resume}
                    disabled={saving}
                    onChange={(e) =>
                      configure({
                        options: { ...prefs.options, resume: e.target.checked },
                      })
                    }
                  />
                </label>
                <p>
                  이번 실행 중 끊긴 송신을 최대 5회 재시도합니다. 일시정지한
                  작업은 제외됩니다.
                </p>
                <label>
                  전체 송신 속도
                  <select
                    disabled={saving}
                    value={prefs.options.limit}
                    onChange={(e) =>
                      configure({
                        options: {
                          ...prefs.options,
                          limit: Number(e.target.value),
                        },
                      })
                    }
                  >
                    {[0, 1, 2, 5, 10, 20, 50, 100, 200].map((n) => (
                      <option value={n} key={n}>
                        {n ? n + " MiB/s" : "제한 없음"}
                      </option>
                    ))}
                  </select>
                </label>
                <h2>폴더 동기화</h2>
                <p>
                  앱 실행 중 60초마다 원본을 확인합니다. 변경되면 받는 PC에 새
                  버전으로 저장하며 이전 버전은 유지합니다. 하위 폴더와 숨김
                  파일도 포함됩니다.
                </p>
                {panel?.watch ? (
                  <div className="pair-box">
                    <b>
                      {panel.watch.name} · {panel.watch.note}
                    </b>
                    <small style={{ overflowWrap: "anywhere" }}>
                      {panel.watch.root}
                    </small>
                    <p>
                      {panel.watch.active
                        ? "중지해도 이미 등록된 전송은 전송 관리에 남습니다."
                        : "시작을 누르면 위 폴더의 전체 내용을 이 기기로 보냅니다."}
                    </p>
                    <div className="pair-actions">
                      <Button
                        disabled={saving}
                        variant="outline"
                        onClick={() => watch("stop", panel.watch!.peer)}
                      >
                        {panel.watch.active ? "동기화 중지" : "취소"}
                      </Button>
                      {!panel.watch.active && (
                        <Button
                          disabled={saving}
                          onClick={() => watch("start", panel.watch!.peer)}
                        >
                          동기화 시작
                        </Button>
                      )}
                    </div>
                  </div>
                ) : panel?.pins.length ? (
                  panel.pins.map((p) => (
                    <label key={p.id}>
                      {p.name}
                      <Button
                        variant="outline"
                        disabled={saving}
                        onClick={() => watch("choose", p.id)}
                      >
                        <FolderOpen />
                        원본 폴더 선택
                      </Button>
                    </label>
                  ))
                ) : (
                  <p>먼저 보내기에서 기기를 페어링하세요.</p>
                )}
                <h2>전송 대기열</h2>
                <p>
                  한도를 낮춰도 이미 시작한 작업은 계속됩니다. 앱을 다시 열면
                  남은 송신 대기 작업은 보류됩니다.
                </p>
                {(["send", "receive"] as const).map((key) => (
                  <label key={key}>
                    {key === "send" ? "동시에 보내기" : "동시에 받기"}
                    <select
                      disabled={saving}
                      value={prefs.options[key]}
                      onChange={(e) =>
                        configure({
                          options: {
                            ...prefs.options,
                            [key]: Number(e.target.value),
                          },
                        })
                      }
                    >
                      {[1, 2, 3].map((n) => (
                        <option key={n} value={n}>
                          {n}건
                        </option>
                      ))}
                    </select>
                  </label>
                ))}
                <h2>Windows 알림과 시작</h2>
                <label>
                  수신 요청 및 전송 결과 알림
                  <input
                    className="os-toggle"
                    type="checkbox"
                    role="switch"
                    checked={prefs.options.alerts}
                    disabled={saving}
                    onChange={(e) =>
                      configure({
                        options: { ...prefs.options, alerts: e.target.checked },
                      })
                    }
                  />
                </label>
                <label>
                  로그인 시 트레이에서 시작
                  <input
                    className="os-toggle"
                    type="checkbox"
                    role="switch"
                    checked={prefs.startup}
                    disabled={saving}
                    onChange={(e) => configure({ startup: e.target.checked })}
                  />
                </label>
                {demo ? (
                  <p>미리보기의 설정은 Windows에 적용되지 않습니다.</p>
                ) : (
                  <>
                    <p>
                      설치판에서 알림을 확인하세요. 파일명과 기기명은 표시하지
                      않습니다.
                    </p>
                    <Button
                      variant="outline"
                      disabled={saving || !prefs.options.alerts}
                      onClick={() => configure({ test: true })}
                    >
                      시험 알림 보내기
                    </Button>
                  </>
                )}
                {!demo && (
                  <>
                    <h2>시스템 트레이</h2>
                    <label>
                      창을 닫아도 수신 대기와 전송이 계속됩니다.
                      <Button
                        variant="outline"
                        aria-label="Ferry 종료"
                        onClick={() => invoke("quit").catch(notify)}
                      >
                        Ferry 종료
                      </Button>
                    </label>
                  </>
                )}
                <h2>연결 진단</h2>
                {!demo &&
                  peers
                    .filter((d) => d.ready)
                    .map((d) => (
                      <div className="probe" key={d.id}>
                        <div>
                          <strong>{d.name}</strong>
                          <span>{d.route}</span>
                          <Button
                            variant="outline"
                            disabled={!!probing || total > 0}
                            onClick={() => measure(d.id)}
                          >
                            {probing === d.id ? "측정 중…" : "속도 측정"}
                          </Button>
                        </div>
                        {probes[d.id] && (
                          <div className="throughput" role="status">
                            <span>
                              보내기 <b>{probes[d.id].up.toFixed(1)} Mbps</b>
                            </span>
                            <span>
                              받기 <b>{probes[d.id].down.toFixed(1)} Mbps</b>
                            </span>
                            <span>
                              앱 응답 <b>{probes[d.id].ping.toFixed(1)} ms</b>
                            </span>
                          </div>
                        )}
                      </div>
                    ))}
                {!demo && (
                  <p>
                    양쪽 PC에서 Ferry 1.1 이상을 실행하세요. 전송이 없을 때
                    방향별 8 MiB를 메모리로 주고받습니다. 회선과 앱의 암호화
                    처리 속도가 함께 반영됩니다. 분당 최대 3회 측정할 수
                    있습니다.
                  </p>
                )}
                <p>
                  {net.status} · {net.detail}
                </p>
                <p>
                  {net.name}　{net.ip}
                </p>
                <button onClick={scan} className="link">
                  <RefreshCw />
                  다시 확인
                </button>
                <h2>수신 보안</h2>
                <p>
                  기본값은 직접 승인입니다. 자동 수신은 신뢰하는 기기에만
                  켜세요. 같은 이름의 파일은 새 이름으로 저장합니다.
                </p>
                {!demo && panel && (
                  <>
                    <label>
                      이번 실행 중 파일 수신
                      <Button
                        variant="outline"
                        aria-label={panel.off ? "수신 켜기" : "수신 끄기"}
                        onClick={() =>
                          handlePair(panel.off ? "enable" : "disable")
                        }
                      >
                        {panel.off ? "수신 켜기" : "수신 끄기"}
                      </Button>
                    </label>
                    <h2>페어링한 기기</h2>
                    {!panel.pins.length && (
                      <p>보내기에서 상대 기기를 선택해 등록하세요.</p>
                    )}
                    {panel.pins.map((p) => (
                      <div key={p.id} className="pair-box">
                        <b>{p.name}</b>
                        <small>SHA-256 · {p.fingerprint}</small>
                        <small style={{ overflowWrap: "anywhere" }}>
                          {p.folder || "수락할 때 폴더 선택"}
                        </small>
                        <div className="pair-actions">
                          <Button
                            disabled={saving}
                            variant="outline"
                            onClick={() => destination(p, "choose")}
                          >
                            {p.folder ? "폴더 변경" : "저장 폴더 지정"}
                          </Button>
                          {p.folder && (
                            <button
                              disabled={saving}
                              className="link"
                              onClick={() => destination(p, "clear")}
                            >
                              초기화
                            </button>
                          )}
                        </div>
                        {p.folder && (
                          <>
                            <label>
                              자동 수신
                              <input
                                className="os-toggle"
                                type="checkbox"
                                role="switch"
                                disabled={saving}
                                checked={p.auto}
                                onChange={() =>
                                  p.auto
                                    ? destination(p, "off")
                                    : setAllow(p.id)
                                }
                              />
                            </label>
                            {!p.auto && allow === p.id && (
                              <>
                                <p>
                                  이 기기에서 보낸 모든 파일을 승인 없이
                                  저장합니다. 시작프로그램이나 실행 경로가 아닌
                                  수신 전용 폴더인지 확인하세요.
                                </p>
                                <div className="pair-actions">
                                  <Button
                                    variant="outline"
                                    onClick={() => setAllow("")}
                                  >
                                    취소
                                  </Button>
                                  <Button
                                    disabled={saving}
                                    onClick={() => destination(p, "on")}
                                  >
                                    자동 수신 허용
                                  </Button>
                                </div>
                              </>
                            )}
                          </>
                        )}
                        {forget === p.id ? (
                          <div className="pair-actions">
                            <Button
                              variant="outline"
                              onClick={() => setForget("")}
                            >
                              취소
                            </Button>
                            <Button onClick={() => handlePair("forget", p.id)}>
                              이 PC에서 등록 해제
                            </Button>
                          </div>
                        ) : (
                          <button
                            className="link"
                            onClick={() => setForget(p.id)}
                          >
                            페어링 해제
                          </button>
                        )}
                      </div>
                    ))}
                  </>
                )}
              </section>
            </>
          )}
        </div>
      </main>
      {message && (
        <div className="toast" role="status">
          {message}
          <IconBtn title="닫기" onClick={() => setMessage("")}>
            <X />
          </IconBtn>
        </div>
      )}
    </div>
  );
}
function Chart({ values }: { values: number[] }) {
  const max = Math.max(80, ...values.map((v) => Math.ceil(v / 20000000) * 20));
  const points = values
    .map(
      (v, i) =>
        String((800 * i) / Math.max(1, values.length - 1)) +
        "," +
        (120 - (120 * v) / 1e6 / max),
    )
    .join(" ");
  return (
    <div className="chart">
      <svg
        role="img"
        aria-label="최근 전송 속도"
        viewBox="0 0 800 120"
        preserveAspectRatio="none"
      >
        <defs>
          <linearGradient id="fill" x1="0" y1="0" x2="0" y2="1">
            <stop stopColor="currentColor" stopOpacity=".32" />
            <stop offset="1" stopColor="currentColor" stopOpacity=".01" />
          </linearGradient>
        </defs>
        {[1, 40, 80, 119].map((v) => (
          <line
            key={v}
            x1="0"
            y1={v}
            x2="800"
            y2={v}
            stroke="currentColor"
            opacity=".16"
            strokeDasharray="4 5"
          />
        ))}
        {values.length > 1 && (
          <>
            <polygon
              points={"0,120 " + points + " 800,120"}
              fill="url(#fill)"
            />
            <polyline
              points={points}
              fill="none"
              stroke="currentColor"
              strokeWidth="2.4"
              strokeLinejoin="round"
              vectorEffect="non-scaling-stroke"
            />
          </>
        )}
      </svg>
      <div>
        <small>{max}</small>
        <small>{max / 2}</small>
        <small>0</small>
      </div>
    </div>
  );
}
createRoot(document.getElementById("root")!).render(<App />);
