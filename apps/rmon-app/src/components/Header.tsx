import { memo, useMemo } from "react";
import { fmtBytes, fmtGb, fmtGrowth, fmtLoad, fmtPct, plural, PRESSURE_LABEL } from "../format";
import type { HistoryPoint, HostStats, SystemMemory } from "../types";
import { HistoryChart } from "./HistoryChart";

interface Props {
  system: SystemMemory;
  host: HostStats;
  degraded: boolean;
  history: HistoryPoint[];
  takenAt: number;
}

/** Тренд занятой памяти за последние 5 минут, байт/мин; null, когда данных мало. */
function memTrend(history: HistoryPoint[]): number | null {
  if (history.length < 2) return null;
  const last = history[history.length - 1];
  const t0 = last.t - 5 * 60;
  let prev = history[0];
  for (const p of history) {
    if (p.t <= t0) prev = p;
    else break;
  }
  const dt = last.t - prev.t;
  if (dt < 60) return null;
  return ((last.used - prev.used) / dt) * 60;
}

export const Header = memo(function Header({ system: s, host, degraded, history, takenAt }: Props) {
  const trend = useMemo(() => memTrend(history), [history]);
  const diskFreePct = host.disk_total > 0 ? (host.disk_free / host.disk_total) * 100 : 100;
  const cores = typeof navigator !== "undefined" ? navigator.hardwareConcurrency || 0 : 0;
  const loadHot = cores > 0 && host.load1 > cores;
  const trendDir = trend == null ? null : trend > 50 * 1024 ? "рост" : trend < -50 * 1024 ? "спад" : "ровно";
  const loadTitle =
    `Нагрузка: ${fmtLoad(host.load1)} за 1 мин, ${fmtLoad(host.load5)} за 5 мин, ${fmtLoad(host.load15)} за 15 мин` +
    (cores ? ` · ${cores} ${plural(cores, "ядро", "ядра", "ядер")}` : "");
  return (
    <header className="header">
      {degraded && (
        <span className="degraded" title="система перегружена: сводка частичная">
          данные неполные
        </span>
      )}
      <div className="summary">
        <div className="stats">
          <span className={`pressure p-${s.pressure}`} title={`Давление памяти: ${PRESSURE_LABEL[s.pressure]}, доступно ${s.available_pct} %`}>
            <span className="dot" />
            {PRESSURE_LABEL[s.pressure]}
          </span>
          <span title={`Занято ${fmtBytes(s.used)} из ${fmtBytes(s.total)}`}>
            Занято <b>{fmtBytes(s.used)}</b>
          </span>
          <span className={s.available_pct < 15 ? "stat-warn" : undefined} title="Доля свободной и кэшируемой памяти">
            доступно <b>{fmtPct(s.available_pct)} %</b>
          </span>
          <span
            className={s.swap_used > 0 ? "stat-warn" : undefined}
            title={s.swap_total ? `Своп ${fmtBytes(s.swap_used)} из ${fmtBytes(s.swap_total)}` : "Своп не выделен"}
          >
            Своп <b>{fmtBytes(s.swap_used)}</b>
          </span>
          <span className={loadHot ? "stat-warn" : undefined} title={loadTitle}>
            Load <b>{fmtLoad(host.load1)}</b>
          </span>
          <span
            className={diskFreePct < 10 ? "stat-warn" : undefined}
            title={host.disk_total ? `Свободно на диске ${fmtBytes(host.disk_free)} из ${fmtBytes(host.disk_total)}` : "Свободно на диске"}
          >
            диск свободно <b>{fmtGb(host.disk_free)}</b> из {fmtGb(host.disk_total)} ГБ
          </span>
          {trend != null && (
            <span
              className={trendDir === "рост" ? "trend-up" : trendDir === "спад" ? "trend-down" : undefined}
              title="Тренд занятой памяти за последние 5 минут"
            >
              {trendDir === "ровно" ? "ровно" : <>{trendDir} <b>{fmtGrowth(trend)} МБ/мин</b></>}
            </span>
          )}
        </div>
        <MemoryBar s={s} />
      </div>
      <HistoryChart history={history} total={s.total} now={takenAt} />
    </header>
  );
});

const SEGMENTS = [
  { key: "app", label: "Приложения", cls: "seg-app" },
  { key: "wired", label: "Wired", cls: "seg-wired" },
  { key: "compressed", label: "Сжато", cls: "seg-compressed" },
  { key: "other", label: "Прочее", cls: "seg-other" },
  { key: "cached_files", label: "Кэш", cls: "seg-cached" },
  { key: "free", label: "Свободно", cls: "seg-free" },
] as const;

function MemoryBar({ s }: { s: SystemMemory }) {
  // Сегменты складываются в total (ядро гарантирует used + cached + free = total и
  // used = app + wired + compressed + other); нормируем по сумме на случай округлений.
  const sum = SEGMENTS.reduce((a, g) => a + Math.max(0, s[g.key]), 0) || 1;
  return (
    <div className="membar-wrap">
      <div className="membar" role="img" aria-label="Разбивка памяти">
        {SEGMENTS.map((g) => (
          <div
            key={g.key}
            className={`seg ${g.cls}`}
            style={{ width: `${(Math.max(0, s[g.key]) / sum) * 100}%` }}
            title={`${g.label}: ${fmtBytes(s[g.key])}`}
          />
        ))}
      </div>
      <div className="legend">
        {SEGMENTS.map((g) => (
          <span key={g.key}>
            <i className={`sw ${g.cls}`} />
            {g.label} <b>{fmtBytes(s[g.key])}</b>
          </span>
        ))}
      </div>
    </div>
  );
}
