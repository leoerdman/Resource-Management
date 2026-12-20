//! HTML-отчёт «голос оптимизации»: что было с памятью за период, что сейчас и что делать.
//!
//! Один самодостаточный файл без внешних ресурсов (inline CSS/SVG). Данные — из ленты
//! состояния ([`crate::timeline`]), журналов сторожа и действий ([`crate::journal`]), событий
//! Jetsam и живого среза. Пересобирается командой `rmon report`.

use std::collections::HashMap;
use std::path::Path;

use crate::analyze::app_groups;
use crate::collect::Collector;
use crate::fmt;
use crate::model::{Pressure, SystemMemory};
use crate::timeline::{HistoryReport, gb_hours, log_path};

/// Предел точек графика, чтобы SVG не раздувался.
const MAX_CHART_POINTS: usize = 500;
/// Сколько последних записей журналов показывать в отчёте.
const JOURNAL_LIMIT: usize = 80;

/// Полный HTML-отчёт за последние `hours` часов (1…720).
pub fn html_report(hours: u32) -> String {
    let hours = hours.clamp(1, 24 * 30);
    let now = crate::collect::unix_now();
    let from = now.saturating_sub(u64::from(hours) * 3600);
    let report = crate::timeline::report(hours);
    let (gb_groups, gb_procs) = gb_hours(&log_path(), from, now);
    let journal = journal_window(from, JOURNAL_LIMIT);
    let jetsam = jetsam_since(from);
    let kills = kills_since(from);
    let live = live_snapshot();

    let mut out = String::with_capacity(128 * 1024);
    out.push_str(&head(hours));
    out.push_str(&header(hours, from, now, report.records));
    out.push_str(&summary(&report, &gb_groups, &jetsam, &kills));
    out.push_str(&chart(&report));
    out.push_str(&episodes(&report));
    out.push_str(&events_section(&report.events));
    out.push_str(&rankings(&gb_groups, &gb_procs));
    out.push_str(&kills_section(&kills));
    out.push_str(&guard_journal(&journal));
    out.push_str(&jetsam_section(&jetsam));
    out.push_str(&now_section(&live));
    out.push_str(&advice(&report, &gb_groups, &gb_procs, &live));
    out.push_str(&footer(hours));
    out.push_str("</body></html>\n");
    out
}

// ───────────────────────── шапка и стили ─────────────────────────

fn head(hours: u32) -> String {
    format!(
        "<!DOCTYPE html><html lang=\"ru\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<title>rmon — {hours} ч</title><style>{}</style></head><body>",
        CSS
    )
}

fn header(hours: u32, from: u64, now: u64, records: u64) -> String {
    format!(
        "<header><h1>rmon — что происходило за {hours} ч</h1>\
<div class=\"sub\">{} → {} · {} записей ленты · сгенерировано {}</div></header>",
        fmt_ts(from),
        fmt_ts(now),
        records,
        fmt_ts(now),
    )
}

fn footer(hours: u32) -> String {
    format!(
        "<footer>Сгенерировано rmon по ленте состояния и журналам. Пересобрать: <span class=\"mono\">rmon report --hours {hours}</span>.</footer>"
    )
}

const CSS: &str = "
:root{color-scheme:light dark;--bg:#12141a;--fg:#e8eaf0;--dim:#9aa1ad;--line:#2a2e38;--accent:#7dd3fc;--warn:#fbbf24;--crit:#f87171;--green:#4ade80}
*{box-sizing:border-box}
body{margin:0;font:15px/1.5 -apple-system,BlinkMacSystemFont,\"Segoe UI\",sans-serif;background:var(--bg);color:var(--fg)}
header{padding:28px 40px 8px}
header h1{margin:0;font-size:26px;font-weight:700;letter-spacing:-.02em}
header .sub{color:var(--dim);margin-top:4px}
main,section{max-width:1280px;margin:0 auto;padding:0 40px}
section{padding:28px 40px}
h2{font-size:19px;font-weight:700;margin:0 0 16px;letter-spacing:-.01em}
table{width:100%;border-collapse:collapse;font-variant-numeric:tabular-nums}
th,td{padding:7px 12px;text-align:left;border-right:1px solid var(--line);white-space:nowrap;overflow:hidden;text-overflow:ellipsis;max-width:420px}
th:last-child,td:last-child{border-right:none}
thead th{border-bottom:2px solid var(--line);color:var(--dim);font-weight:600;font-size:13px}
tbody td{border-bottom:1px solid var(--line)}
.num{text-align:right}
.dim{color:var(--dim)}
.strong{font-weight:600}
.mono{font-family:ui-monospace,SFMono-Regular,Menlo,monospace}
.pill{display:inline-block;padding:2px 9px;border-radius:999px;font-size:12px;font-weight:600}
.pill-red{background:rgba(248,113,113,.15);color:var(--crit)}
.pill-yellow{background:rgba(251,191,36,.15);color:var(--warn)}
.pill-green{background:rgba(74,222,128,.15);color:var(--green)}
.cards{display:grid;grid-template-columns:repeat(auto-fit,minmax(200px,1fr));gap:14px;margin-top:18px}
.card{border:1px solid var(--line);padding:14px 16px}
.card .k{color:var(--dim);font-size:13px}
.card .v{font-size:22px;font-weight:700;margin-top:4px}
.card .s{color:var(--dim);font-size:13px;margin-top:2px}
.chart-box{border:1px solid var(--line);padding:6px}
.chart-box svg{display:block;width:100%;height:auto}
.legend{color:var(--dim);font-size:13px;margin-top:10px;display:flex;gap:18px;flex-wrap:wrap}
.legend i{display:inline-block;width:11px;height:11px;margin-right:6px;vertical-align:-1px}
.sw-used{background:#7dd3fc}.sw-swap{background:#fbbf24}.sw-compressed{background:#c084fc}
.band-warning{background:rgba(251,191,36,.35)}.band-critical{background:rgba(248,113,113,.4)}
.zone-red-row td{background:rgba(248,113,113,.06)}
.zone-yellow-row td{background:rgba(251,191,36,.05)}
.advice li{margin:8px 0}
footer{max-width:1280px;margin:40px auto 60px;padding:0 40px;color:var(--dim);font-size:13px}
";

// ───────────────────────── сводка ─────────────────────────

fn summary(
    r: &HistoryReport,
    gb_groups: &[crate::timeline::GbHourRow],
    jetsam: &[JetsamEvent],
    kills: &[Kill],
) -> String {
    let mut peak_used = 0u64;
    let mut peak_swap = 0u64;
    let mut min_avail = 100u8;
    for p in &r.points {
        peak_used = peak_used.max(p.used_max);
        peak_swap = peak_swap.max(p.swap_max);
        min_avail = min_avail.min(p.available_min);
    }
    let critical = r.episodes.iter().filter(|e| e.pressure == Pressure::Critical).count();
    let top = gb_groups.first();
    let freed: u64 = kills.iter().map(|k| k.reclaimed).sum();
    let cards = [
        ("Эпизоды давления", r.episodes.len().to_string(), format!("критических: {critical}")),
        ("Пик занято", fmt::bytes(peak_used), String::new()),
        ("Пик свопа", fmt::bytes(peak_swap), String::new()),
        ("Минимум доступно", format!("{} %", min_avail), String::new()),
        ("Событий Jetsam", jetsam.len().to_string(), String::new()),
        ("Снято процессов", kills.len().to_string(), format!("освобождено {}", fmt::bytes(freed))),
        (
            "Лидер по ГБ·ч",
            top.map_or("—".to_string(), |t| t.name.clone()),
            top.map_or(String::new(), |t| fmt::bytes(t.peak_mem)),
        ),
    ];
    let cards: String = cards
        .iter()
        .map(|(k, v, s)| format!("<div class=\"card\"><div class=\"k\">{k}</div><div class=\"v\">{v}</div><div class=\"s\">{s}</div></div>"))
        .collect();
    format!("<main><h2>Сводка</h2><div class=\"cards\">{cards}</div></main>")
}

// ───────────────────────── график ─────────────────────────

fn chart(r: &HistoryReport) -> String {
    if r.points.is_empty() {
        return "<section><h2>Память, своп, давление</h2><p class=\"dim\">Лента состояния пуста за период.</p></section>".to_string();
    }
    let points = &r.points;
    let step = (points.len() as f64 / MAX_CHART_POINTS as f64).ceil().max(1.0) as usize;
    let sampled: Vec<&crate::timeline::HistorySample> = points.iter().step_by(step).collect();
    let span = (r.to.saturating_sub(r.from)).max(1) as f64;
    let mut max = 1u64;
    for p in &sampled {
        max = max.max(p.used_max).max(p.swap_max).max(p.compressed_max);
    }
    let w = 1200.0;
    let h = 400.0;
    let x = |t: u64| -> f64 { (t.saturating_sub(r.from)) as f64 / span * w };
    let y = |v: u64| -> f64 { h - v as f64 / max as f64 * h };

    let polyline = |f: fn(&crate::timeline::HistorySample) -> u64| -> String {
        sampled.iter().map(|p| format!("{:.1},{:.1}", x(p.t), y(f(p)))).collect::<Vec<_>>().join(" ")
    };
    let area = |f: fn(&crate::timeline::HistorySample) -> u64| -> String {
        let pts = sampled.iter().map(|p| format!("{:.1},{:.1}", x(p.t), y(f(p)))).collect::<Vec<_>>().join(" ");
        format!("M0,{h} L{pts} L{w},{h} Z")
    };
    let mut bands = String::new();
    let mut prev_p = Pressure::Normal;
    let mut band_start = x(sampled[0].t);
    for p in &sampled {
        if p.pressure != prev_p {
            if prev_p != Pressure::Normal {
                let color = if prev_p == Pressure::Critical { "band-critical" } else { "band-warning" };
                bands.push_str(&format!(
                    "<rect x=\"{:.1}\" y=\"0\" width=\"{:.1}\" height=\"{h:.0}\" class=\"{color}\"/>",
                    band_start,
                    x(p.t) - band_start
                ));
            }
            band_start = x(p.t);
            prev_p = p.pressure;
        }
    }
    if prev_p != Pressure::Normal {
        let color = if prev_p == Pressure::Critical { "band-critical" } else { "band-warning" };
        bands.push_str(&format!(
            "<rect x=\"{:.1}\" y=\"0\" width=\"{:.1}\" height=\"{h:.0}\" class=\"{color}\"/>",
            band_start,
            w - band_start
        ));
    }
    let used = polyline(|p| p.used_max);
    let swap = polyline(|p| p.swap_max);
    let compressed = polyline(|p| p.compressed_max);
    let grid = (0..=4).map(|i| {
        let gy = h * i as f64 / 4.0;
        let label = fmt::bytes((max as f64 * (4 - i) as f64 / 4.0) as u64);
        // Подпись над линией, но внутри viewBox: нижняя (0) не должна выпасть за край.
        let ly = (gy - 4.0).max(14.0);
        format!("<line x1=\"0\" x2=\"{w:.0}\" y1=\"{gy:.1}\" y2=\"{gy:.1}\" stroke=\"var(--line)\" stroke-width=\"1\"/><text x=\"6\" y=\"{ly:.1}\" class=\"dim\" font-size=\"12\">{label}</text>")
    }).collect::<String>();
    let svg = format!(
        "<svg viewBox=\"0 0 {w:.0} {h:.0}\" preserveAspectRatio=\"xMidYMid meet\" role=\"img\">\
<rect width=\"{w:.0}\" height=\"{h:.0}\" fill=\"transparent\"/>{bands}{grid}\
<polygon points=\"{}\" fill=\"rgba(125,211,252,.12)\"/>\
<polyline points=\"{compressed}\" fill=\"none\" stroke=\"#c084fc\" stroke-width=\"2\"/>\
<polyline points=\"{swap}\" fill=\"none\" stroke=\"#fbbf24\" stroke-width=\"2\"/>\
<polyline points=\"{used}\" fill=\"none\" stroke=\"#7dd3fc\" stroke-width=\"2.5\"/></svg>",
        area(|p| p.used_max),
    );
    let legend = "<div class=\"legend\"><span><i class=\"sw-used\"></i>Занято</span><span><i class=\"sw-swap\"></i>Своп</span><span><i class=\"sw-compressed\"></i>Сжато</span><span><i class=\"band-warning\"></i>повышенное давление</span><span><i class=\"band-critical\"></i>критическое</span></div>";
    format!("<section><h2>Память, своп, давление</h2><div class=\"chart-box\">{svg}</div>{legend}</section>")
}

// ───────────────────────── эпизоды ─────────────────────────

fn episodes(r: &HistoryReport) -> String {
    let mut rows = String::new();
    for e in r.episodes.iter().rev().take(30) {
        let zone = match e.zone.as_deref() {
            Some("red") => "<span class=\"pill pill-red\">красная</span>",
            Some("yellow") => "<span class=\"pill pill-yellow\">жёлтая</span>",
            _ => "<span class=\"dim\">нет</span>",
        };
        let top =
            e.top_name.as_deref().map(|n| format!("{n} · {}", fmt::bytes(e.top_mem))).unwrap_or_else(|| "—".into());
        rows.push_str(&format!(
            "<tr class=\"{}\"><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{} %</td><td>{}</td></tr>",
            if e.zone.as_deref() == Some("red") { "zone-red-row" } else if e.zone.as_deref() == Some("yellow") { "zone-yellow-row" } else { "" },
            fmt_ts(e.from),
            fmt::episode_duration(e.from, e.to, e.samples),
            e.pressure.as_str(),
            zone,
            fmt::bytes(e.peak_used),
            fmt::bytes(e.peak_swap),
            e.peak_available,
            top,
        ));
    }
    if rows.is_empty() {
        return "<section><h2>Эпизоды давления</h2><p class=\"dim\">Повышенного давления за период не было.</p></section>".to_string();
    }
    format!(
        "<section><h2>Эпизоды давления</h2><table><thead><tr><th>Начало</th><th>Длительность</th><th>Давление</th><th>Зона</th><th class=\"num\">Пик занято</th><th class=\"num\">Пик свопа</th><th class=\"num\">Мин. доступно</th><th>Топ-процесс</th></tr></thead><tbody>{rows}</tbody></table></section>"
    )
}

// ───────────────────────── события жизни процессов ─────────────────────────

fn events_section(events: &[crate::timeline::HistoryEvent]) -> String {
    if events.is_empty() {
        return "<section><h2>События жизни тяжёлых процессов</h2><p class=\"dim\">Тяжёлые процессы не появлялись и не исчезали.</p></section>".to_string();
    }
    let mut rows = String::new();
    for e in events.iter().rev().take(50) {
        rows.push_str(&format!("<tr><td>{}</td><td>{}</td></tr>", fmt_ts(e.ts), esc(&e.text)));
    }
    format!(
        "<section><h2>События жизни тяжёлых процессов</h2><table><thead><tr><th>Когда</th><th>Событие</th></tr></thead><tbody>{rows}</tbody></table></section>"
    )
}

// ───────────────────────── рейтинги по ГБ·ч ─────────────────────────

fn rankings(gb_groups: &[crate::timeline::GbHourRow], gb_procs: &[crate::timeline::GbHourRow]) -> String {
    let gb = |v: f64| format!("{:.0} ГБ·ч", v.round());
    let groups: String = gb_groups
        .iter()
        .take(12)
        .map(|g| {
            format!(
                "<tr><td class=\"strong\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td></tr>",
                g.name,
                gb(g.gb_hours),
                fmt::bytes(g.peak_mem)
            )
        })
        .collect();
    let procs: String = gb_procs
        .iter()
        .take(15)
        .map(|p| {
            format!(
                "<tr><td>{}</td><td class=\"strong\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"dim\" title=\"{}\">{}</td></tr>",
                p.pid.map_or_else(String::new, |v| v.to_string()),
                esc(&p.name),
                gb(p.gb_hours),
                fmt::bytes(p.peak_mem),
                esc(&p.cmd),
                esc(&clip(&p.cmd, 60)),
            )
        })
        .collect();
    let table = |rows: String, head: &str| -> String {
        if rows.is_empty() {
            return "<p class=\"dim\">Нет данных.</p>".to_string();
        }
        format!("<table><thead><tr>{head}</tr></thead><tbody>{rows}</tbody></table>")
    };
    let g = table(groups, "<th>Группа</th><th class=\"num\">ГБ·ч</th><th class=\"num\">Пик памяти</th>");
    let p = table(
        procs,
        "<th>pid</th><th>Процесс</th><th class=\"num\">ГБ·ч</th><th class=\"num\">Пик</th><th>Команда</th>",
    );
    format!(
        "<section><h2>Топ групп и процессов по ГБ·ч</h2><p class=\"dim\">ГБ·ч — интеграл памяти по времени: сколько памяти × часов занял объект за период.</p>{g}<p></p>{p}</section>"
    )
}

// ───────────────────────── журнал сторожа и действий ─────────────────────────

fn guard_journal(entries: &[crate::journal::JournalEntry]) -> String {
    if entries.is_empty() {
        return "<section><h2>Журнал сторожа и действий</h2><p class=\"dim\">Записей нет.</p></section>".to_string();
    }
    let mut rows = String::new();
    for e in entries {
        let src = match e.source {
            crate::journal::Source::Guard => "<span class=\"pill pill-yellow\">сторож</span>",
            crate::journal::Source::Rmon => "<span class=\"pill pill-green\">действие</span>",
        };
        let ts = e.ts.map_or_else(|| "—".to_string(), fmt_ts);
        rows.push_str(&format!("<tr><td>{ts}</td><td>{src}</td><td>{}</td></tr>", e.text));
    }
    format!(
        "<section><h2>Журнал сторожа и действий</h2><table><thead><tr><th>Время</th><th>Источник</th><th>Событие</th></tr></thead><tbody>{rows}</tbody></table></section>"
    )
}

// ───────────────────────── снятия ─────────────────────────

struct Kill {
    when: String,
    name: String,
    pid: i64,
    reclaimed: u64,
}

fn kills_since(from: u64) -> Vec<Kill> {
    crate::journal::actions_recent(4000)
        .into_iter()
        .filter(|e| e.ts.is_some_and(|ts| ts >= from))
        .filter(|e| e.raw["exited"].as_bool() == Some(true))
        .map(|e| Kill {
            when: e.ts.map_or_else(|| "—".to_string(), fmt_ts),
            name: e.raw["name"].as_str().unwrap_or("?").to_string(),
            pid: e.raw["pid"].as_i64().unwrap_or(0),
            reclaimed: e.raw["reclaimed"].as_u64().unwrap_or(0),
        })
        .collect()
}

fn kills_section(kills: &[Kill]) -> String {
    if kills.is_empty() {
        return "<section><h2>Снятия сторожа и rmon</h2><p class=\"dim\">За период ничего не снимали.</p></section>"
            .to_string();
    }
    let mut by_name: HashMap<&str, (usize, u64)> = HashMap::new();
    for k in kills {
        let e = by_name.entry(k.name.as_str()).or_default();
        e.0 += 1;
        e.1 += k.reclaimed;
    }
    let mut names: Vec<(&str, (usize, u64))> = by_name.into_iter().collect();
    names.sort_by(|a, b| b.1.0.cmp(&a.1.0).then(b.1.1.cmp(&a.1.1)));
    let mut agg = String::new();
    for (name, (n, mb)) in names.into_iter().take(10) {
        agg.push_str(&format!(
            "<tr><td>{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td></tr>",
            esc(name),
            n,
            fmt::bytes(mb)
        ));
    }
    let mut rows = String::new();
    for k in kills.iter().rev().take(60) {
        rows.push_str(&format!(
            "<tr><td>{}</td><td>{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td></tr>",
            k.when,
            esc(&k.name),
            k.pid,
            fmt::bytes(k.reclaimed),
        ));
    }
    format!(
        "<section><h2>Снятия сторожа и rmon</h2><div style=\"display:grid;grid-template-columns:1.3fr 1fr;gap:18px;align-items:start\">\
<div><table><thead><tr><th>Когда</th><th>Процесс</th><th class=\"num\">pid</th><th class=\"num\">Освобождено</th></tr></thead><tbody>{rows}</tbody></table></div>\
<div><table><thead><tr><th>Кого снимали чаще</th><th class=\"num\">раз</th><th class=\"num\">всего</th></tr></thead><tbody>{agg}</tbody></table></div>\
</div></section>"
    )
}

// ───────────────────────── Jetsam ─────────────────────────

fn jetsam_section(events: &[JetsamEvent]) -> String {
    if events.is_empty() {
        return "<section><h2>События Jetsam</h2><p class=\"dim\">За период система не выгружала процессы по памяти.</p></section>".to_string();
    }
    let mut rows = String::new();
    for e in events {
        let top = e.top.first().map(|(n, m)| format!("{n} · {}", fmt::bytes(*m))).unwrap_or_else(|| "—".into());
        rows.push_str(&format!(
            "<tr class=\"zone-red-row\"><td>{}</td><td class=\"strong\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td>{}</td></tr>",
            e.time, e.largest, fmt::bytes(e.free), fmt::bytes(e.compressor), top,
        ));
    }
    format!(
        "<section><h2>События Jetsam</h2><table><thead><tr><th>Время</th><th>Крупнейший процесс</th><th class=\"num\">Свободно</th><th class=\"num\">Сжато</th><th>Крупнейший по страницам</th></tr></thead><tbody>{rows}</tbody></table></section>"
    )
}

// ───────────────────────── сейчас ─────────────────────────

struct Live {
    system: SystemMemory,
    load1: f32,
    load5: f32,
    load15: f32,
    disk_free: u64,
    disk_total: u64,
    uptime_secs: u64,
    groups: Vec<crate::model::AppGroup>,
    top: Vec<crate::model::ProcessInfo>,
}

fn live_snapshot() -> Option<Live> {
    let mut c = Collector::new().ok()?;
    let snap = c.snapshot().ok()?;
    let host = c.host_stats();
    let groups = app_groups(&snap);
    let mut top = snap.processes.clone();
    top.sort_by_key(|p| std::cmp::Reverse(p.reclaim()));
    top.truncate(12);
    Some(Live {
        system: snap.system,
        load1: host.load1,
        load5: host.load5,
        load15: host.load15,
        disk_free: host.disk_free,
        disk_total: host.disk_total,
        uptime_secs: host.uptime_secs,
        groups,
        top,
    })
}

fn now_section(live: &Option<Live>) -> String {
    let Some(l) = live else {
        return "<section><h2>Сейчас</h2><p class=\"dim\">Не удалось снять срез.</p></section>".to_string();
    };
    let m = &l.system;
    let zone = crate::guard::judge_zone(m, &crate::config::global().guard.red).0;
    let zone_pill = match zone {
        crate::guard::Zone::Red => "<span class=\"pill pill-red\">красная</span>",
        crate::guard::Zone::Yellow => "<span class=\"pill pill-yellow\">жёлтая</span>",
        crate::guard::Zone::Green => "<span class=\"pill pill-green\">зелёная</span>",
    };
    let cards = [
        ("Давление", m.pressure.as_str().to_string(), format!("зона {zone_pill}")),
        ("Занято", fmt::bytes(m.used), format!("из {}", fmt::bytes(m.total))),
        ("Своп", fmt::bytes(m.swap_used), format!("из {}", fmt::bytes(m.swap_total))),
        ("Сжато", fmt::bytes(m.compressed), String::new()),
        ("Доступно", format!("{} %", m.available_pct), fmt::bytes(m.reclaimable())),
        ("Load", format!("{:.2} / {:.2} / {:.2}", l.load1, l.load5, l.load15), "за 1/5/15 мин".to_string()),
        ("Диск свободно", fmt::bytes(l.disk_free), format!("из {}", fmt::bytes(l.disk_total))),
        ("Работает", fmt::duration_human(l.uptime_secs), String::new()),
    ];
    let cards: String = cards
        .iter()
        .map(|(k, v, s)| format!("<div class=\"card\"><div class=\"k\">{k}</div><div class=\"v\">{v}</div><div class=\"s\">{s}</div></div>"))
        .collect();
    let mut groups = String::new();
    for g in l.groups.iter().take(10) {
        groups.push_str(&format!(
            "<tr><td class=\"strong\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td></tr>",
            g.name,
            g.count,
            fmt::bytes(g.footprint)
        ));
    }
    let mut top = String::new();
    for p in &l.top {
        top.push_str(&format!(
            "<tr><td>{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"dim\">{}</td></tr>",
            p.pid,
            p.name,
            fmt::bytes(p.reclaim()),
            p.app_group
        ));
    }
    format!(
        "<section><h2>Сейчас</h2><div class=\"cards\">{cards}</div><h2 style=\"margin-top:24px\">Приложения</h2><table><thead><tr><th>Приложение</th><th class=\"num\">Проц.</th><th class=\"num\">Память</th></tr></thead><tbody>{groups}</tbody></table><h2 style=\"margin-top:24px\">Топ процессов</h2><table><thead><tr><th>pid</th><th>Имя</th><th class=\"num\">Память</th><th>Приложение</th></tr></thead><tbody>{top}</tbody></table></section>"
    )
}

// ───────────────────────── что делать ─────────────────────────

fn advice(
    r: &HistoryReport,
    gb_groups: &[crate::timeline::GbHourRow],
    gb_procs: &[crate::timeline::GbHourRow],
    live: &Option<Live>,
) -> String {
    let mut items = Vec::new();
    let critical = r.episodes.iter().filter(|e| e.pressure == Pressure::Critical).count();
    let peak_swap = r.points.iter().map(|p| p.swap_max).max().unwrap_or(0);
    if critical > 0 {
        items.push(format!(
            "Критических эпизодов памяти за период: {critical}. Красное копится и снимает само — см. «Журнал сторожа»; если сторожа нет, включите его (`rmon guard on`)."
        ));
    }
    if let Some(g) = gb_groups.first()
        && g.gb_hours > 0.0
    {
        items.push(format!(
            "Больше всего памяти по ГБ·ч держала группа «{}» — {} ГБ·ч (пик {}). Её прогоны — первые кандидаты на завершение по окончании работы.",
            g.name,
            (g.gb_hours).round(),
            fmt::bytes(g.peak_mem)
        ));
    }
    if let Some(p) = gb_procs.first()
        && let Some(pid) = p.pid
    {
        items.push(format!(
            "Отдельный процесс {} (pid {}) держал {} ГБ·ч (пик {}). Если он больше не нужен — `rmon why {pid}` покажет, кто его запустил и можно ли снять.",
            p.name, pid, p.gb_hours.round(), fmt::bytes(p.peak_mem)
        ));
    }
    if peak_swap > 4 * crate::model::GIB {
        items.push(format!(
            "Своп достигал {} — ОЗУ не хватало, система вытесняла на диск. После разгрузки дайте свопу схлопнуться; постоянный своп > 4 ГБ — сигнал, что нужно меньше одновременных прогонов.",
            fmt::bytes(peak_swap)
        ));
    }
    if let Some(l) = live {
        let m = &l.system;
        if m.swap_used > 4 * crate::model::GIB {
            items.push(format!("Прямо сейчас своп {} — самое время снять лишние прогоны.", fmt::bytes(m.swap_used)));
        }
        if m.available_pct <= 10 {
            items.push(format!("Доступно всего {} % памяти — компьютер на пределе.", m.available_pct));
        }
        if l.disk_total > 0 && l.disk_free < 10 * crate::model::GIB {
            items.push(format!(
                "На диске данных осталось {} — своп и логи могут упереться в место.",
                fmt::bytes(l.disk_free)
            ));
        }
    }
    if items.is_empty() {
        items.push("Заметных проблем с памятью за период нет.".to_string());
    }
    let lis: String = items.iter().map(|i| format!("<li>{i}</li>")).collect();
    format!("<section><h2>Что делать</h2><ul class=\"advice\">{lis}</ul></section>")
}

// ───────────────────────── Jetsam-чтение ─────────────────────────

struct JetsamEvent {
    time: String,
    largest: String,
    free: u64,
    compressor: u64,
    top: Vec<(String, u64)>,
}

fn jetsam_since(from: u64) -> Vec<JetsamEvent> {
    let dir = Path::new("/Library/Logs/DiagnosticReports");
    let Ok(read) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out = Vec::new();
    for entry in read.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("JetsamEvent-") || !name.ends_with(".ips") {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        let Ok(mtime) = meta.modified() else { continue };
        let Ok(secs) = mtime.duration_since(std::time::UNIX_EPOCH) else { continue };
        if secs.as_secs() < from {
            continue;
        }
        if let Some(ev) = parse_jetsam(&entry.path()) {
            out.push(ev);
        }
    }
    out.sort_by(|a, b| b.time.cmp(&a.time));
    out
}

fn parse_jetsam(path: &Path) -> Option<JetsamEvent> {
    let text = std::fs::read_to_string(path).ok()?;
    let (header, body) = text.split_once('\n')?;
    let time = serde_json::from_str::<serde_json::Value>(header.trim()).ok()?.get("timestamp")?.as_str()?.to_string();
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    let largest = v.get("largestProcess").and_then(|x| x.as_str()).unwrap_or("?").to_string();
    let ms = v.get("memoryStatus")?;
    let page = ms.get("pageSize").and_then(|x| x.as_u64()).unwrap_or(16_384);
    let free = ms.get("memoryPages").and_then(|m| m.get("free")).and_then(|x| x.as_u64()).unwrap_or(0) * page;
    let compressor = ms.get("compressorSize").and_then(|x| x.as_u64()).unwrap_or(0) * page;
    let mut top: Vec<(String, u64)> = v
        .get("processes")?
        .as_array()?
        .iter()
        .filter_map(|p| {
            let name = p.get("name")?.as_str()?.to_string();
            let pages = p.get("rpages").and_then(|x| x.as_u64()).unwrap_or(0);
            Some((name, pages * page))
        })
        .collect();
    top.sort_by_key(|(_, m)| std::cmp::Reverse(*m));
    top.truncate(5);
    Some(JetsamEvent { time, largest, free, compressor, top })
}

// ───────────────────────── журналы за окно ─────────────────────────

fn journal_window(from: u64, limit: usize) -> Vec<crate::journal::JournalEntry> {
    let mut out: Vec<crate::journal::JournalEntry> =
        crate::journal::read_recent(limit * 2).into_iter().filter(|e| e.ts.is_none_or(|ts| ts >= from)).collect();
    out.reverse();
    out.truncate(limit);
    out
}

// ───────────────────────── время и текст ─────────────────────────

/// Укоротить строку по символам (последний символ — «…»).
fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

/// Экранировать текст для HTML.
fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Локальное время «2026-12-20 15:54» из unix-секунд.
#[cfg(unix)]
fn fmt_ts(ts: u64) -> String {
    let t = ts as libc::time_t;
    let mut tm = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: tm — живой буфер нужного типа, t — значение времени.
    let ok = unsafe { libc::localtime_r(&t, tm.as_mut_ptr()) };
    if ok.is_null() {
        return ts.to_string();
    }
    // SAFETY: localtime_r вернул не-null — буфер заполнен.
    let tm = unsafe { tm.assume_init() };
    format!("{:04}-{:02}-{:02} {:02}:{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min)
}

#[cfg(not(unix))]
fn fmt_ts(ts: u64) -> String {
    let days = ts / 86_400;
    let rem = ts % 86_400;
    let (h, m) = (rem / 3600, (rem % 3600) / 60);
    format!("d{days} {h:02}:{m:02}")
}

// ───────────────────────── тесты ─────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_is_self_contained_and_valid() {
        let html = html_report(24);
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(html.contains("</html>"));
        // Без внешних сетевых ресурсов.
        assert!(!html.contains("http://") && !html.contains("https://"), "нет внешних URL");
        assert!(!html.contains("<script src=") && !html.contains("<link "), "нет внешних скриптов/стилей");
        assert!(html.contains("<svg"), "график есть");
    }

    #[test]
    fn gb_hours_ranks_by_memory_over_time() {
        let dir = std::env::temp_dir().join(format!("rmon-gbh-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("timeline.jsonl");
        let lines = [
            r#"{"ts":1000,"top":[{"pid":1,"name":"big","mem":2000},{"pid":2,"name":"small","mem":100}]}"#,
            r#"{"ts":1060,"top":[{"pid":1,"name":"big","mem":2000},{"pid":2,"name":"small","mem":100}]}"#,
        ]
        .join("\n");
        std::fs::write(&path, lines + "\n").unwrap();
        let (groups, procs) = gb_hours(&path, 900, 1200);
        assert_eq!(groups[0].name, "big");
        assert!(groups[0].gb_hours > groups[1].gb_hours, "большая память — больше ГБ·ч");
        assert_eq!(procs[0].name, "big");
        assert_eq!(procs[0].pid, Some(1));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn fmt_ts_formats_locally() {
        let s = fmt_ts(0);
        assert!(!s.is_empty());
    }
}
