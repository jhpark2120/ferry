export type Device = {
  id: string;
  name: string;
  os: string;
  ip: string;
  online: boolean;
  ready: boolean;
  route?: string;
};
export type Net = {
  status: string;
  name: string;
  ip: string;
  peers: Device[];
  detail: string;
};
export type Job = {
  id: string;
  name: string;
  size: number;
  priority?: boolean;
  position?: number;
  files?: number;
  folders?: number;
  peer: string;
  peer_id?: string;
  reused?: number;
  saved?: number;
  batch_bytes?: number;
  ack_ms?: number;
  commit_ms?: number | null;
  phase: string;
  bytes: number;
  history: number[];
  hash: string;
  path: string;
  received: boolean;
  until: number;
};
export const phase: Record<string, string> = {
  queued: "순서 대기",
  held: "재시작 후 보류",
  preparing: "원본 재확인 중",
  disconnected: "연결 중단",
  reconnecting: "이어보내기 준비 중",
  pending: "승인 대기",
  sending: "전송 중",
  paused: "일시정지",
  done: "완료",
  cancelled: "취소됨",
  expired: "만료됨",
  declined: "거절됨",
  error: "실패",
  checking: "검증 중",
  committing: "저장 중",
  hashing: "준비 중",
};
export const active = (j: Job) =>
  [
    "sending",
    "paused",
    "checking",
    "committing",
    "reconnecting",
    "preparing",
  ].includes(j.phase);
export function bytes(n: number) {
  let i = 0;
  for (; n >= 1024 && i < 4; i++) n /= 1024;
  return (
    n.toLocaleString("ko", { maximumFractionDigits: 2 }) +
    " " +
    ["B", "KB", "MB", "GB", "TB"][i]
  );
}
export const percent = (j: Job) =>
  j.phase === "done" ? 100 : j.size ? Math.floor((j.bytes * 100) / j.size) : 0;
