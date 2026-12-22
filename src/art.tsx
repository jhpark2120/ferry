import {
  FileText,
  FileArchive,
  Image,
  File,
  Film,
  Monitor,
  Laptop,
  ArrowUp,
} from "lucide-react";
export function DeviceArt({ index }: { index: number }) {
  const Icon = index === 0 ? Laptop : Monitor;
  return (
    <span className={"device-art art" + (index % 3)}>
      <Icon size={28} strokeWidth={1.7} />
    </span>
  );
}
export function FileArt({ name }: { name: string }) {
  const ext = name.split(".").pop()?.toLowerCase() || "";
  const [I, c] =
    ext === "pdf"
      ? [FileText, "red"]
      : ["png", "webp", "jpg"].includes(ext)
        ? [Image, "blue"]
        : ["zip", "7z"].includes(ext)
          ? [FileArchive, "gold"]
          : ["mp4", "mov"].includes(ext)
            ? [Film, "violet"]
            : [File, "blue"];
  return (
    <span className={"file-art " + c}>
      <I size={23} strokeWidth={1.8} />
    </span>
  );
}
export function FolderArt() {
  return (
    <div aria-hidden className="folder-art">
      <svg viewBox="0 0 146 105" width="146" height="105">
        <defs>
          <linearGradient id="bg" x2=".4" y2="1">
            <stop stopColor="#a2cdff" />
            <stop offset="1" stopColor="#3a67f8" />
          </linearGradient>
          <linearGradient id="front" x1=".4" x2=".55" y2="1">
            <stop stopColor="#6ca5ff" />
            <stop offset="1" stopColor="#2759ed" />
          </linearGradient>
        </defs>
        <g transform="rotate(-6 74 56)">
          <path
            d="M26 27 Q26 19 34 19H60L71 29H111Q119 29 119 37V84Q119 91 111 91H34Q26 91 26 84Z"
            fill="url(#bg)"
          />
          <rect
            x="48"
            y="9"
            width="58"
            height="73"
            rx="6"
            fill="#d6e6ff"
            transform="rotate(19 77 45)"
          />
          <g transform="rotate(11 73 49)">
            <rect
              x="41"
              y="13"
              width="62"
              height="72"
              rx="6"
              fill="white"
              stroke="#c4d9ff"
            />
            <path
              d="M52 25H79M52 32H91M52 39H83"
              stroke="#c7dafc"
              strokeWidth="3.4"
              strokeLinecap="round"
            />
          </g>
          <path
            d="M21 48Q20 40 29 40H67L76 46H117Q125 46 123 55L119 85Q118 92 110 92H34Q27 92 26 85Z"
            fill="url(#front)"
            stroke="#739cff"
          />
        </g>
        <path
          d="M14 32h-9m11-7-6-6M129 20h10m-5-5v10"
          fill="none"
          stroke="#8bb2ff"
          strokeWidth="2.5"
          strokeLinecap="round"
        />
      </svg>
      <ArrowUp size={24} strokeWidth={2.6} />
    </div>
  );
}
