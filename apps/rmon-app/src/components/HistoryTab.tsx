import { memo, useCallback, useEffect, useMemo, useRef, useState, type MouseEvent } from "react";
import { backend } from "../api";
import { cwdShort, errText, fmtBytes, fmtDateTime, fmtHm, fmtPct, fmtSecs, plural, PRESSURE_LABEL } from "../format";
import type { HistoryReport, HistorySample, Pressure } from "../types";

const W = 1000;
const H = 180;
/** Автообновление истории: отчёт тяжёлый, поэтому интервал сдержанный. */
const REFRESH_MS = 30000;

const PERIODS = [
  { hours: 24, label: "24 ч" },
  { hours: 72, label: "3 дня" },
  { hours: 120, label: "5 дней" },
];

export const HistoryTab = memo(function HistoryTab() {
  const [hours, setHours] = useState(24);
  const [report, setReport] = useState<HistoryReport | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const requestSeq = useRef(0);

  const load = useCallback(async (hrs: number) => {
    const seq = ++requestSeq.current;
    setLoading(true);
    setError(null);
    try {
      const b = await backend();
      const next = await b.readHistory(hrs);
      if (seq === requestSeq.current) setReport(next);
    } catch (e) {
      if (seq === requestSeq.current) setError(errText(e));
    } finally {
      if (seq === requestSeq.current) setLoading(false);
    }
  }, []);

  useEffect(() => {
    setReport(null);
    load(hours);
    const id = setInterval(() => void load(hours), REFRESH_MS);
    return () => clearInterval(id);
  }, [hours, load]);

  const episodes = useMemo(() => (report ? [...report.episodes].sort((a, b) => b.from - a.from) : []), [report]);
  const groups = useMemo(() => (report ? [...report.groups].sort((a, b) => b.peak_mem - a.peak_mem) : []), [report]);
  const processes = useMemo(() => (report ? [...report.processes].sort((a, b) => b.peak_mem - a.peak_mem) : []), [report]);
  const peaks = useMemo(() => (report ? [...report.peaks].sort((a, b) => b.ts - a.ts) : []), [report]);
  const events = useMemo(() => (report ? [...report.events].sort((a, b) => b.ts - a.ts) : []), [report]);

  return (
    <div className="pane-scroll history-tab">
      <div className="history-head">
        <div className="seg-ctl" role="group" aria-label="Период истории">
          {PERIODS.map((p) => (
            <button key={p.hours} className={p.hours === hours ? "on" : ""} onClick={() => setHours(p.hours)}>
              {p.label}
            </button>
          ))}
        </div>
        {report && (
          <span className="dim small">
            {fmtDateTime(report.from)} — {fmtDateTime(report.to)} · {report.records.toLocaleString("ru-RU")}{" "}
            {plural(report.records, "запись", "записи", "записей")} ленты
          </span>
        )}
      </div>

      {error && <div className="error pad">Не удалось прочитать историю: {error}</div>}
      {loading && !report && !error && <div className="empty">Загружаю историю…</div>}
      {!loading && !error && report && !report.points.length && (
        <div className="empty">За выбранный период лента состояния пуста. Она начнёт заполняться после запуска Resource Monitor.</div>
      )}

      {report && report.points.length > 0 && (
        <>
          <HistoryReportChart report={report} />
          <HistoryStats report={report} />

          <section className="history-section">
            <h2>Эпизоды давления</h2>
            {episodes.length ? (
              <div className="history-table-wrap">
                <table className="history-table">
                  <thead>
                    <tr>
                      <th>Период</th>
                      <th>Длительность</th>
                      <th>Давление</th>
                      <th>Зона</th>
                      <th className="num">Пик занято</th>
                      <th className="num">Пик свопа</th>
                      <th className="num">Мин. доступно</th>
                      <th>Топ-процесс</th>
                    </tr>
                  </thead>
                  <tbody>
                    {episodes.map((e) => (
                      <tr key={`${e.from}-${e.to}`} className={e.zone === "red" ? "zone-red-row" : e.zone === "yellow" ? "zone-yellow-row" : ""}>
                        <td className="nowrap">
                          {fmtDateTime(e.from)} — {fmtDateTime(e.to)}
                        </td>
                        <td>{e.samples <= 1 ? "разовый всплеск" : fmtSecs(Math.max(0, e.to - e.from))}</td>
                        <td>
                          <span className={`p-${e.pressure}`}>{PRESSURE_LABEL[e.pressure]}</span>
                        </td>
                        <td>
                          <ZoneBadge zone={e.zone} />
                        </td>
                        <td className="num">{fmtBytes(e.peak_used)}</td>
                        <td className="num">{fmtBytes(e.peak_swap)}</td>
                        <td className="num">{fmtPct(e.peak_available)} %</td>
                        <td>
                          {e.top_name ?? "—"}
                          {e.top_name ? <span className="dim"> · {fmtBytes(e.top_mem)}</span> : null}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            ) : (
              <div className="history-none">Эпизодов повышенного давления за период нет.</div>
            )}
          </section>

          <section className="history-section">
            <h2>Группы приложений</h2>
            <div className="history-table-wrap">
              <table className="history-table">
                <thead>
                  <tr>
                    <th>Группа</th>
                    <th className="num">Пик памяти</th>
                    <th className="num">Среднее</th>
                    <th className="num">Максимум процессов</th>
                    <th>Когда пик</th>
                  </tr>
                </thead>
                <tbody>
                  {groups.map((g) => (
                    <tr key={g.name}>
                      <td className="strong">{g.name}</td>
                      <td className="num">{fmtBytes(g.peak_mem)}</td>
                      <td className="num">{fmtBytes(g.avg_mem)}</td>
                      <td className="num" title={g.max_count == null ? "нет данных в старых записях" : undefined}>
                        {g.max_count == null ? "—" : g.max_count}
                      </td>
                      <td>{fmtDateTime(g.peak_ts)}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </section>

          <section className="history-section">
            <h2>Процессы</h2>
            <div className="history-table-wrap">
              <table className="history-table history-procs">
                <thead>
                  <tr>
                    <th>Имя</th>
                    <th>Группа</th>
                    <th>Родитель</th>
                    <th>Каталог</th>
                    <th className="num">Пик памяти</th>
                    <th>Время пика</th>
                    <th className="num">Макс. CPU</th>
                    <th className="num">Записей</th>
                  </tr>
                </thead>
                <tbody>
                  {processes.map((p) => (
                    <tr key={`${p.pid}-${p.first_ts}`}>
                      <td className="strong ellipsis" title={p.cmd}>
                        {p.name}
                      </td>
                      <td>{p.group}</td>
                      <td>{p.parent ?? "—"}</td>
                      <td>{p.cwd ? cwdShort(p.cwd) : "—"}</td>
                      <td className="num">{fmtBytes(p.peak_mem)}</td>
                      <td>{fmtDateTime(p.peak_ts)}</td>
                      <td className="num">{fmtPct(p.max_cpu)} %</td>
                      <td className="num">{p.samples.toLocaleString("ru-RU")}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </section>

          <section className="history-section">
            <h2>События процессов</h2>
            {events.length ? (
              <div className="history-table-wrap">
                <table className="history-table">
                  <thead>
                    <tr>
                      <th>Время</th>
                      <th>Событие</th>
                    </tr>
                  </thead>
                  <tbody>
                    {events.map((e) => (
                      <tr key={`${e.ts}-${e.text}`}>
                        <td className="nowrap">{fmtDateTime(e.ts)}</td>
                        <td className="ellipsis" title={e.text}>
                          {e.text}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            ) : (
              <div className="history-none">Событий процессов за период нет.</div>
            )}
          </section>

          <section className="history-section">
            <h2>Пики периода</h2>
            {peaks.length ? (
              <div className="history-table-wrap">
                <table className="history-table">
                  <thead>
                    <tr>
                      <th>Время</th>
                      <th>Давление</th>
                      <th>Зона</th>
                      <th className="num">Занято</th>
                      <th className="num">Своп</th>
                      <th className="num">Сжато</th>
                      <th className="num">Доступно</th>
                      <th className="num">Диск</th>
                      <th>Топ-процесс</th>
                    </tr>
                  </thead>
                  <tbody>
                    {peaks.map((p) => (
                      <tr key={p.ts}>
                        <td>{fmtDateTime(p.ts)}</td>
                        <td>
                          <span className={`p-${p.pressure}`}>{PRESSURE_LABEL[p.pressure]}</span>
                        </td>
                        <td>
                          <ZoneBadge zone={p.zone} />
                        </td>
                        <td className="num">{fmtBytes(p.used)}</td>
                        <td className="num">{fmtBytes(p.swap_used)}</td>
                        <td className="num">{fmtBytes(p.compressed)}</td>
                        <td className="num">{fmtPct(p.available_pct)} %</td>
                        <td className="num" title={p.disk_free == null ? "нет данных в старых записях" : undefined}>
                          {p.disk_free == null ? "—" : fmtBytes(p.disk_free)}
                        </td>
                        <td className="ellipsis" title={p.top_cmd}>
                          {p.top_name ?? "—"}
                          {p.top_group ? <span className="dim"> · {p.top_group}</span> : null}
                          {p.top_name ? <span className="dim"> · {fmtBytes(p.top_mem)}</span> : null}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            ) : (
              <div className="history-none">Отдельных пиков за период не найдено.</div>
            )}
          </section>
        </>
      )}
    </div>
  );
});

const HistoryStats = memo(function HistoryStats({ report }: ChartProps) {
  const stats = useMemo(() => {
    let peakUsed = 0;
    let peakSwap = 0;
    let minAvail = 100;
    for (const p of report.points) {
      peakUsed = Math.max(peakUsed, p.used_max);
      peakSwap = Math.max(peakSwap, p.swap_max);
      minAvail = Math.min(minAvail, p.available_min);
    }
    const critical = report.episodes.filter((e) => e.pressure === "critical").length;
    return { peakUsed, peakSwap, minAvail, critical };
  }, [report.points, report.episodes]);

  return (
    <div className="history-summary">
      <div className={stats.critical ? "history-stat history-stat-red" : "history-stat"}>
        <span className="dim small">Эпизоды давления</span>
        <b>{report.episodes.length}</b>
        <span className="dim small">
          {stats.critical ? `из них критических ${stats.critical}` : "критических нет"}
        </span>
      </div>
      <div className="history-stat">
        <span className="dim small">Пик занятой памяти</span>
        <b>{fmtBytes(stats.peakUsed)}</b>
      </div>
      <div className={stats.peakSwap > 0 ? "history-stat history-stat-swap" : "history-stat"}>
        <span className="dim small">Пик свопа</span>
        <b>{stats.peakSwap > 0 ? fmtBytes(stats.peakSwap) : "не было"}</b>
      </div>
      <div className="history-stat">
        <span className="dim small">Минимум свободной памяти</span>
        <b>{fmtPct(stats.minAvail)} %</b>
      </div>
      <div className="history-stat">
        <span className="dim small">Группы · процессы</span>
        <b>
          {report.groups.length} · {report.processes.length}
        </b>
      </div>
    </div>
  );
});

function ZoneBadge({ zone }: { zone: string | null }) {
  if (zone === "red") return <span className="hzone hzone-red">красная</span>;
  if (zone === "yellow") return <span className="hzone hzone-yellow">жёлтая</span>;
  return <span className="hzone hzone-none">нет</span>;
}

interface ChartProps {
  report: HistoryReport;
}

interface ChartBand {
  x: number;
  w: number;
  p: Pressure;
}

const HistoryReportChart = memo(function HistoryReportChart({ report }: ChartProps) {
  const [hover, setHover] = useState<number | null>(null);
  const boxRef = useRef<HTMLDivElement>(null);
  const points = report.points;
  const span = Math.max(1, report.to - report.from);

  const geo = useMemo(() => {
    let max = 1;
    for (const p of points) max = Math.max(max, p.used_max, p.swap_max, p.compressed_max);
    max *= 1.07;
    const x = (t: number) => ((t - report.from) / span) * W;
    const y = (v: number) => H - (v / max) * H;
    const path = (value: (p: HistorySample) => number) => {
      let d = "";
      for (let i = 0; i < points.length; i++) {
        const p = points[i];
        d += `${i ? "L" : "M"}${x(p.t).toFixed(1)} ${y(value(p)).toFixed(1)}`;
      }
      return d;
    };
    const bands: ChartBand[] = [];
    for (let i = 0; i < points.length; i++) {
      const p = points[i];
      if (p.pressure === "normal") continue;
      const x1 = x(p.t);
      const x2 = i + 1 < points.length ? x(points[i + 1].t) : W;
      const last = bands[bands.length - 1];
      if (last && last.p === p.pressure && Math.abs(last.x + last.w - x1) < 0.01) last.w = x2 - last.x;
      else bands.push({ x: x1, w: x2 - x1, p: p.pressure });
    }
    const area = points.length
      ? `${path((p) => p.used_max)}L${x(points[points.length - 1].t).toFixed(1)} ${H}L${x(points[0].t).toFixed(1)} ${H}Z`
      : "";
    let peakIdx = -1;
    for (let i = 0; i < points.length; i++) if (peakIdx < 0 || points[i].used_max > points[peakIdx].used_max) peakIdx = i;
    const ticks = [0, 0.25, 0.5, 0.75, 1].map((f) => {
      const t = report.from + span * f;
      return { f, label: span <= 86400 ? fmtHm(t) : fmtDateTime(t) };
    });
    return { max, x, bands, ticks, area, peak: peakIdx >= 0 ? points[peakIdx] : null, used: path((p) => p.used_max), swap: path((p) => p.swap_max), compressed: path((p) => p.compressed_max) };
  }, [points, report.from, span]);

  const onMove = (e: MouseEvent) => {
    const box = boxRef.current;
    if (!box || !points.length) return;
    const r = box.getBoundingClientRect();
    const t = report.from + ((e.clientX - r.left) / r.width) * span;
    let lo = 0;
    let hi = points.length - 1;
    while (lo < hi) {
      const mid = (lo + hi) >> 1;
      if (points[mid].t < t) lo = mid + 1;
      else hi = mid;
    }
    if (lo > 0 && Math.abs(points[lo - 1].t - t) < Math.abs(points[lo].t - t)) lo--;
    setHover(lo);
  };

  const hp = hover != null ? points[hover] : null;
  const hx = hp ? (geo.x(hp.t) / W) * 100 : 0;

  return (
    <div className="chart history-chart">
      <div className="chart-box" ref={boxRef} onMouseMove={onMove} onMouseLeave={() => setHover(null)}>
        <svg viewBox={`0 0 ${W} ${H}`} preserveAspectRatio="none" aria-label="График памяти за выбранный период">
          <defs>
            <linearGradient id="hist-used-fill" x1="0" y1="0" x2="0" y2="1">
              <stop offset="0%" className="fill-used-a" />
              <stop offset="100%" className="fill-used-b" />
            </linearGradient>
          </defs>
          {geo.bands.map((b, i) => (
            <rect key={i} x={b.x} y={0} width={b.w} height={H} className={`band band-${b.p}`} />
          ))}
          {[0.25, 0.5, 0.75].map((f) => (
            <line key={f} x1={0} x2={W} y1={H * f} y2={H * f} className="grid" />
          ))}
          {geo.area && <path d={geo.area} fill="url(#hist-used-fill)" stroke="none" />}
          <path d={geo.compressed} className="line line-compressed" />
          <path d={geo.swap} className="line line-swap" />
          <path d={geo.used} className="line line-used" />
          {geo.peak && (
            <circle cx={geo.x(geo.peak.t)} cy={H - (geo.peak.used_max / geo.max) * H} r={3} className="dot-peak" />
          )}
        </svg>
        <span className="axis axis-top">{fmtBytes(geo.max)}</span>
        <span className="axis axis-mid">{fmtBytes(geo.max / 2)}</span>
        {hp && (
          <>
            <div className="cursor" style={{ left: `${hx}%` }} />
            <div className={hx > 58 ? "tip tip-left" : "tip"} style={{ left: `${hx}%` }}>
              <div>
                {fmtDateTime(hp.t)} · <span className={`p-${hp.pressure}`}>{PRESSURE_LABEL[hp.pressure]}</span>
              </div>
              <div>
                <i className="sw sw-used" />
                Занято {fmtBytes(hp.used_max)}
              </div>
              <div>
                <i className="sw sw-swap" />
                Своп {fmtBytes(hp.swap_max)} · <i className="sw sw-compressed" /> сжато {fmtBytes(hp.compressed_max)}
              </div>
              {hp.top_name && (
                <div>
                  Топ: {hp.top_name}
                  {hp.top_group ? ` · ${hp.top_group}` : ""} — {fmtBytes(hp.top_mem)}
                </div>
              )}
            </div>
          </>
        )}
      </div>
      <div className="history-xaxis">
        {geo.ticks.map((t) => (
          <span key={t.f} style={{ left: `${t.f * 100}%` }}>
            {t.label}
          </span>
        ))}
      </div>
      <div className="legend chart-legend">
        <span>
          <i className="sw sw-used" />
          Занято
        </span>
        <span>
          <i className="sw sw-swap" />
          Своп
        </span>
        <span>
          <i className="sw sw-compressed" />
          Сжато
        </span>
        <span>
          <i className="sw band-warning" />
          повышенное давление
        </span>
        <span>
          <i className="sw band-critical" />
          критическое давление
        </span>
      </div>
    </div>
  );
});
