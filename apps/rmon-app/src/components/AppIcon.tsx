import { memo, useEffect, useState } from "react";
import { backend } from "../api";

/**
 * Значок приложения: настоящая иконка из .app-бандла (её отдаёт Rust и кэширует
 * на диск), а пока она не пришла или бандла нет — монограмма в скруглённом
 * квадрате, оттенок которой выводится из имени. Один вызов на приложение за
 * запуск окна: результат держится в памяти.
 */

const GLYPHS: Record<string, string> = {
  "Google Chrome": "◉",
  "Google Chrome Dev": "◉",
  "Google Chrome Canary": "◉",
  "Google Chrome (headless)": "◌",
  Safari: "◇",
  "Telegram Lite": "✈",
  Telegram: "✈",
  "M Code Desktop": "⌘",
  "Claude Code": "✳",
  ChatGPT: "✦",
  "Visual Studio Code": "‹›",
  Code: "‹›",
  "Resource Monitor": "▤",
  Terminal: "›_",
  iTerm2: "›_",
  node: "⬢",
  python3: "⨀",
  Python: "⨀",
  ollama: "◍",
  Docker: "⬓",
  Figma: "◈",
  Slack: "#",
  Spotify: "♫",
  Finder: "▢",
  WindowServer: "▣",
  mds_stores: "⁂",
  mds: "⁂",
  fseventsd: "≈",
  postgres: "▥",
  redis: "▤",
  bun: "◒",
  deno: "◑",
};

const pending = new Map<string, Promise<string | null>>();
const resolved = new Map<string, string | null>();

function loadIcon(exe: string): Promise<string | null> {
  let p = pending.get(exe);
  if (!p) {
    p = backend()
      .then((b) => b.appIcon(exe))
      .catch(() => null);
    pending.set(exe, p);
  }
  return p;
}

function hue(name: string): number {
  let h = 2166136261;
  for (let i = 0; i < name.length; i++) {
    h ^= name.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return (h >>> 0) % 360;
}

function monogram(name: string): string {
  const words = name.split(/[\s._\-/]+/).filter(Boolean);
  const initials = words.length > 1 ? (words[0][0] + words[1][0]).toUpperCase() : (words[0]?.[0] ?? "").toUpperCase();
  return GLYPHS[name] ?? (initials || "•");
}

export const AppIcon = memo(function AppIcon({ name, exe, size }: { name: string; exe?: string | null; size?: number }) {
  const [url, setUrl] = useState<string | null>(() => (exe ? resolved.get(exe) ?? null : null));

  useEffect(() => {
    if (!exe) return;
    const known = resolved.get(exe);
    if (known !== undefined) {
      setUrl(known);
      return;
    }
    let alive = true;
    loadIcon(exe).then((u) => {
      resolved.set(exe, u);
      if (alive) setUrl(u);
    });
    return () => {
      alive = false;
    };
  }, [exe]);

  const style = {
    "--tone": String(hue(name)),
    ...(size ? { width: size, height: size, fontSize: size * 0.55 } : null),
  } as React.CSSProperties;

  return (
    <span className={url ? "app-icon has-img" : "app-icon"} style={style} aria-hidden="true" title={name}>
      {url ? <img src={url} alt="" loading="lazy" /> : monogram(name)}
    </span>
  );
});
