import { type Job, type Net } from "./types";
const pc = (id: string, name: string, last: number, online = true) => ({
  id,
  name,
  os: "Windows",
  ip: "100.78.24." + last,
  online,
  ready: online,
});
export const network: Net = {
  status: "연결됨",
  name: "내 데스크톱",
  ip: "100.78.24.12",
  detail: "Tailscale · 예시 환경",
  peers: [
    pc("1", "작업용 노트북", 31),
    pc("2", "스튜디오 PC", 65),
    pc("3", "거실 PC", 76, false),
  ],
};
let data = [
  22, 29, 24, 38, 41, 36, 44, 56, 50, 58, 51, 48, 51, 49, 54, 61, 59, 63, 57,
  55, 49, 54, 58, 49, 43, 45, 36, 42, 48, 44, 57, 55, 58, 54, 65, 64, 71, 68,
  59, 65, 57, 55, 58, 54, 48, 51, 57, 60, 55, 54, 57, 61, 59, 62, 60, 64, 60,
  56, 59, 54, 53, 48.6,
];
export function sample(
  id: string,
  name: string,
  peer: string,
  mb: number,
  phase: string,
  received: boolean,
): Job {
  const size = Math.round(mb * 1048576);
  return {
    id,
    name,
    peer,
    size,
    phase,
    received,
    history: phase === "sending" ? data.map((v) => v * 1e6) : [],
    bytes:
      phase === "done"
        ? size
        : phase === "sending"
          ? Math.round(size * 0.642)
          : 0,
    hash: "",
    path: "다운로드  /  받은 파일",
    until: Date.now() / 1000 + 120,
  };
}
export const examples = () => [
  sample("1", "제주 여행 원본.zip", "작업용 노트북", 18432, "sending", false),
  sample("2", "브랜드 가이드.pdf", "스튜디오 PC", 12.4, "pending", true),
  sample("3", "여름 사진 모음.zip", "작업용 노트북", 842, "pending", true),
  sample("4", "오프닝 영상.mp4", "스튜디오 PC", 2460, "done", true),
  sample("5", "회의록.pdf", "작업용 노트북", 2.8, "done", false),
  sample("6", "배경화면.png", "스튜디오 PC", 6.1, "done", true),
];
