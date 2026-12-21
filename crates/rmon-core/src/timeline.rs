//! Лента истории: запись обогащённых снимков в `timeline.jsonl` (хранится 5 суток)
//! и отчёт за период для окна и CLI.
//!
//! Строка ленты компактная (≈2–3 КБ): система целиком, нагрузка, диск, топ процессов
//! с группой, родителем и рабочим каталогом, топ приложений, подозреваемые и зона сторожа.
//! Читатель потоковый: файл не поднимается в память целиком, точки графика прореживаются
//! по бакетам, а сводки (пики, эпизоды, группы, процессы) считаются за один проход.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use serde::de::{IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::analyze::{SuspectKind, short_cmd};
use crate::config;
use crate::model::{HostStats, Pressure, ProcessInfo, Snapshot};
use crate::monitor::Dashboard;

/// Путь ленты состояния.
pub fn log_path() -> PathBuf {
    config::log_dir().join("timeline.jsonl")
}

/// Сколько процессов хранить в каждой строке ленты.
pub const TOP_RECORD: usize = 12;

/// Сколько групп приложений хранить в каждой строке ленты.
const GROUPS_RECORD: usize = 12;

/// Сколько точек графика отдавать окну/CLI за период.
const MAX_POINTS: u64 = 1000;

// ───────────────────────── запись ─────────────────────────

/// Версия ленты v4: короткие ключи, чтобы 5 суток помещались скромно. Читатель принимает
/// и длинные ключи v1/v2 (см. `#[serde(alias)]` на `RawRecord`), и v3 с общим ключом `gr`
/// у группы и роста процесса (см. `GroupOrGrowth`).
const RECORD_V: u8 = 4;

#[derive(Serialize)]
struct GuardOut {
    #[serde(rename = "mo")]
    mode: crate::guard::GuardMode,
    #[serde(rename = "zo")]
    zone: Option<crate::guard::Zone>,
    #[serde(rename = "wh")]
    why: String,
    #[serde(rename = "rd")]
    red_for_secs: u64,
}

#[derive(Serialize)]
struct SuspectOut<'a> {
    pid: i32,
    #[serde(rename = "ki")]
    kind: &'a SuspectKind,
    #[serde(rename = "rc")]
    reclaim: u64,
    #[serde(rename = "rs")]
    reason: &'a str,
}

#[derive(Serialize)]
struct GroupOut {
    #[serde(rename = "nm")]
    name: String,
    #[serde(rename = "me")]
    mem: u64,
    #[serde(rename = "cn")]
    count: usize,
}

#[derive(Serialize)]
struct TopOut {
    pid: i32,
    #[serde(rename = "pp")]
    ppid: i32,
    #[serde(rename = "nm")]
    name: String,
    #[serde(rename = "gr")]
    group: String,
    #[serde(rename = "pa", skip_serializing_if = "Option::is_none")]
    parent: Option<String>,
    #[serde(rename = "st")]
    started_at: u64,
    #[serde(rename = "me")]
    mem: u64,
    #[serde(rename = "rs")]
    rss: u64,
    #[serde(rename = "cu")]
    cpu: f32,
    #[serde(rename = "th")]
    threads: u32,
    #[serde(rename = "cw", skip_serializing_if = "Option::is_none")]
    cwd: Option<String>,
    #[serde(rename = "cm")]
    cmd: String,
    /// Рост памяти между записями ленты, байт (`null` — первое появление).
    #[serde(rename = "gw", skip_serializing_if = "Option::is_none")]
    growth: Option<i64>,
}

/// Счётчики VM короткими ключами — [`VmCounters`] экспортируется в TS и свой вид не меняет.
#[derive(Serialize)]
struct VmOut {
    #[serde(rename = "pi")]
    pageins: u64,
    #[serde(rename = "po")]
    pageouts: u64,
    #[serde(rename = "si")]
    swapins: u64,
    #[serde(rename = "so")]
    swapouts: u64,
    #[serde(rename = "co")]
    compressions: u64,
    #[serde(rename = "de")]
    decompressions: u64,
}

#[derive(Serialize)]
struct RecordOut<'a> {
    v: u8,
    ts: u64,
    #[serde(rename = "up")]
    uptime_secs: u64,
    #[serde(rename = "pr")]
    pressure: Pressure,
    #[serde(rename = "av")]
    available_pct: u8,
    #[serde(rename = "us")]
    used: u64,
    #[serde(rename = "ap")]
    app: u64,
    #[serde(rename = "wi")]
    wired: u64,
    #[serde(rename = "cp")]
    compressed: u64,
    #[serde(rename = "ca")]
    cached_files: u64,
    #[serde(rename = "fr")]
    free: u64,
    #[serde(rename = "ot")]
    other: u64,
    #[serde(rename = "swu")]
    swap_used: u64,
    #[serde(rename = "swt")]
    swap_total: u64,
    vm: VmOut,
    #[serde(rename = "ld")]
    load: [f32; 3],
    #[serde(rename = "df")]
    disk_free: u64,
    #[serde(rename = "dt")]
    disk_total: u64,
    #[serde(rename = "tp")]
    top: Vec<TopOut>,
    #[serde(rename = "gr")]
    groups: Vec<GroupOut>,
    #[serde(rename = "su")]
    suspects: Vec<SuspectOut<'a>>,
    #[serde(rename = "gd")]
    guard: Option<GuardOut>,
    /// События жизни тяжёлых процессов: «появился …», «исчез …».
    #[serde(rename = "ev", skip_serializing_if = "Vec::is_empty")]
    events: Vec<String>,
}

fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

/// До десятых — нагрузка точнее не нужна в ленте.
fn round1(v: f32) -> f32 {
    (v * 10.0).round() / 10.0
}

/// Дополнения записи ленты: рост памяти процессов и события жизни тяжёлых.
#[derive(Default)]
pub struct RecordExtras {
    /// Рост памяти между записями по личности процесса, байт (`None` не пишется).
    pub growths: HashMap<(i32, u64), i64>,
    /// «появился …», «исчез …».
    pub events: Vec<String>,
}

/// Собрать строку ленты состояния из сводки и снимка.
///
/// `top` — уже отсортированные по памяти процессы (не больше [`TOP_RECORD`]),
/// `cwds` — кэш рабочих каталогов по личности процесса.
pub fn encode_record(
    d: &Dashboard,
    snap: &Snapshot,
    top: &[&ProcessInfo],
    cwds: &HashMap<(i32, u64), Option<String>>,
    host: HostStats,
    guard: Option<&crate::guard::runner::GuardBrief>,
    extras: &RecordExtras,
) -> String {
    let m = &d.system;
    let by_pid: HashMap<i32, &ProcessInfo> = snap.processes.iter().map(|p| (p.pid, p)).collect();
    let top: Vec<TopOut> = top
        .iter()
        .take(TOP_RECORD)
        .map(|p| {
            let parent =
                if p.ppid > 0 && p.ppid != p.pid { by_pid.get(&p.ppid).map(|q| clip(&q.name, 60)) } else { None };
            let cwd = cwds.get(&(p.pid, p.started_at)).cloned().flatten().map(|c| clip(&c, 120));
            TopOut {
                pid: p.pid,
                ppid: p.ppid,
                name: clip(&p.name, 80),
                group: clip(&p.app_group, 80),
                parent,
                started_at: p.started_at,
                mem: p.reclaim(),
                rss: p.rss,
                cpu: (p.cpu_pct * 10.0).round() / 10.0,
                threads: p.threads,
                cwd,
                cmd: clip(&short_cmd(p), 160),
                growth: extras.growths.get(&(p.pid, p.started_at)).copied(),
            }
        })
        .collect();
    let groups: Vec<GroupOut> = d
        .groups
        .iter()
        .take(GROUPS_RECORD)
        .map(|g| GroupOut { name: clip(&g.name, 80), mem: g.footprint, count: g.count })
        .collect();
    let suspects: Vec<SuspectOut<'_>> = d
        .suspects
        .iter()
        .take(5)
        .map(|s| SuspectOut { pid: s.pid, kind: &s.kind, reclaim: s.reclaim, reason: &s.reason })
        .collect();
    let guard = guard.map(|g| GuardOut {
        mode: g.mode.clone(),
        zone: g.zone,
        why: clip(&g.why, 200),
        red_for_secs: g.red_for_secs,
    });
    let record = RecordOut {
        v: RECORD_V,
        ts: d.taken_at,
        uptime_secs: host.uptime_secs,
        pressure: m.pressure,
        available_pct: m.available_pct,
        used: m.used,
        app: m.app,
        wired: m.wired,
        compressed: m.compressed,
        cached_files: m.cached_files,
        free: m.free,
        other: m.other,
        swap_used: m.swap_used,
        swap_total: m.swap_total,
        vm: VmOut {
            pageins: m.counters.pageins,
            pageouts: m.counters.pageouts,
            swapins: m.counters.swapins,
            swapouts: m.counters.swapouts,
            compressions: m.counters.compressions,
            decompressions: m.counters.decompressions,
        },
        load: [round1(host.load1), round1(host.load5), round1(host.load15)],
        disk_free: host.disk_free,
        disk_total: host.disk_total,
        top,
        groups,
        suspects,
        guard,
        events: extras.events.clone(),
    };
    serde_json::to_string(&record).unwrap_or_else(|_| "{}".to_string())
}

// ───────────────────────── отчёт ─────────────────────────

/// Отчёт по ленте состояния за период — для вкладки «История» и `rmon history`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct HistoryReport {
    /// Начало периода, unix-секунды.
    #[ts(type = "number")]
    pub from: u64,
    /// Конец периода, unix-секунды.
    #[ts(type = "number")]
    pub to: u64,
    /// Сколько записей ленты попало в период.
    #[ts(type = "number")]
    pub records: u64,
    /// Когда отчёт собран, unix-секунды.
    #[ts(type = "number")]
    pub generated_at: u64,
    /// График (прореженные бакеты).
    pub points: Vec<HistorySample>,
    /// Эпизоды повышенного давления/жёлтой или красной зоны сторожа.
    pub episodes: Vec<HistoryEpisode>,
    /// Группы приложений: пик памяти и среднее за период.
    pub groups: Vec<HistoryGroup>,
    /// Процессы: пик памяти и средний CPU за период.
    pub processes: Vec<HistoryProcess>,
    /// Самые тяжёлые моменты периода.
    pub peaks: Vec<HistoryPeak>,
    /// События жизни тяжёлых процессов: «появился …», «исчез …».
    pub events: Vec<HistoryEvent>,
}

/// Событие жизни тяжёлого процесса в ленте.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct HistoryEvent {
    /// Время, unix-секунды.
    #[ts(type = "number")]
    pub ts: u64,
    /// Одна строка по-русски.
    pub text: String,
}

/// Точка графика за период.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct HistorySample {
    /// Конец бакета (последняя запись), unix-секунды.
    #[ts(type = "number")]
    pub t: u64,
    /// Занято памяти: максимум за бакет.
    #[ts(type = "number")]
    pub used_max: u64,
    /// Занято памяти: среднее за бакет.
    #[ts(type = "number")]
    pub used_avg: u64,
    /// Своп: максимум.
    #[ts(type = "number")]
    pub swap_max: u64,
    /// Сжато памяти: максимум.
    #[ts(type = "number")]
    pub compressed_max: u64,
    /// Доступно памяти: минимум, %.
    pub available_min: u8,
    /// Худшее давление за бакет.
    pub pressure: Pressure,
    /// Свободно на диске: минимум за бакет (`null` — старые записи без диска).
    #[ts(type = "number | null")]
    pub disk_free_min: Option<u64>,
    /// Самый крупный процесс в бакете.
    pub top_name: Option<String>,
    /// Его группа.
    pub top_group: Option<String>,
    /// Его память, байт.
    #[ts(type = "number")]
    pub top_mem: u64,
}

/// Эпизод повышенного давления или жёлтой/красной зоны сторожа.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct HistoryEpisode {
    /// Начало, unix-секунды.
    #[ts(type = "number")]
    pub from: u64,
    /// Конец (последняя горячая запись), unix-секунды.
    #[ts(type = "number")]
    pub to: u64,
    /// Худшее давление в эпизоде.
    pub pressure: Pressure,
    /// Худшая зона сторожа: `red`, `yellow` или `null`.
    pub zone: Option<String>,
    /// Пиковое занято памяти, байт.
    #[ts(type = "number")]
    pub peak_used: u64,
    /// Пиковый своп, байт.
    #[ts(type = "number")]
    pub peak_swap: u64,
    /// Минимум доступной памяти, %.
    pub peak_available: u8,
    /// Когда был пик, unix-секунды.
    #[ts(type = "number")]
    pub peak_ts: u64,
    /// Самый крупный процесс на пике.
    pub top_name: Option<String>,
    /// Его память, байт.
    #[ts(type = "number")]
    pub top_mem: u64,
    /// Сколько записей ленты попало в эпизод.
    #[ts(type = "number")]
    pub samples: u64,
}

/// Группа приложений за период.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct HistoryGroup {
    /// Имя группы.
    pub name: String,
    /// Пик памяти группы, байт.
    #[ts(type = "number")]
    pub peak_mem: u64,
    /// Когда был пик, unix-секунды.
    #[ts(type = "number")]
    pub peak_ts: u64,
    /// Средняя память, когда группа была в топе, байт.
    #[ts(type = "number")]
    pub avg_mem: u64,
    /// Максимум процессов в группе (`null` — старые записи без счётчика).
    #[ts(type = "number | null")]
    pub max_count: Option<u32>,
    /// Сколько записей ленты видели группу.
    #[ts(type = "number")]
    pub samples: u64,
}

/// Процесс за период.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct HistoryProcess {
    /// Идентификатор.
    pub pid: i32,
    /// Имя.
    pub name: String,
    /// Группа приложения.
    pub group: String,
    /// Родитель (имя).
    pub parent: Option<String>,
    /// Рабочий каталог (проект).
    pub cwd: Option<String>,
    /// Строка запуска (укороченная).
    pub cmd: String,
    /// Пик памяти, байт.
    #[ts(type = "number")]
    pub peak_mem: u64,
    /// Когда был пик, unix-секунды.
    #[ts(type = "number")]
    pub peak_ts: u64,
    /// Максимальный CPU, %.
    pub max_cpu: f32,
    /// Сколько записей ленты видели процесс.
    #[ts(type = "number")]
    pub samples: u64,
    /// Первое появление, unix-секунды.
    #[ts(type = "number")]
    pub first_ts: u64,
}

/// Тяжёлый момент периода.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct HistoryPeak {
    /// Время, unix-секунды.
    #[ts(type = "number")]
    pub ts: u64,
    /// Давление.
    pub pressure: Pressure,
    /// Зона сторожа: `red`, `yellow` или `null`.
    pub zone: Option<String>,
    /// Занято, байт.
    #[ts(type = "number")]
    pub used: u64,
    /// Своп, байт.
    #[ts(type = "number")]
    pub swap_used: u64,
    /// Сжато, байт.
    #[ts(type = "number")]
    pub compressed: u64,
    /// Доступно, %.
    pub available_pct: u8,
    /// Свободно на диске, байт (`null` — старые записи без диска).
    #[ts(type = "number | null")]
    pub disk_free: Option<u64>,
    /// Самый крупный процесс.
    pub top_name: Option<String>,
    /// Его группа.
    pub top_group: Option<String>,
    /// Его память, байт.
    #[ts(type = "number")]
    pub top_mem: u64,
    /// Его строка запуска.
    pub top_cmd: String,
}

#[derive(Deserialize, Default)]
struct RawRecord {
    #[serde(default)]
    ts: u64,
    #[serde(default, rename = "pr", alias = "pressure")]
    pressure: Pressure,
    #[serde(default = "default_available", rename = "av", alias = "available_pct")]
    available_pct: u8,
    #[serde(default, rename = "us", alias = "used")]
    used: u64,
    #[serde(default, rename = "swu", alias = "swap_used")]
    swap_used: u64,
    #[serde(default, rename = "cp", alias = "compressed")]
    compressed: u64,
    #[serde(default, rename = "df", alias = "disk_free")]
    disk_free: Option<u64>,
    #[serde(default, rename = "tp", alias = "top")]
    top: Vec<RawTop>,
    #[serde(default, rename = "gr", alias = "groups")]
    groups: Vec<RawGroup>,
    #[serde(default, rename = "gd", alias = "guard")]
    guard: Option<RawGuard>,
    #[serde(default, rename = "ev")]
    events: Vec<String>,
}

fn default_available() -> u8 {
    100
}

#[derive(Default)]
struct RawTop {
    pid: i32,
    name: String,
    group: Option<String>,
    parent: Option<String>,
    started_at: u64,
    mem: u64,
    cpu: f32,
    cwd: Option<String>,
    cmd: String,
}

/// Значение ключа `gr` в записях v3: строка — группа процесса, число — рост памяти.
/// Писатель v3 использовал один ключ для обоих полей; читаем обе части без потерь.
enum GroupOrGrowth {
    Group(String),
    Growth,
}

impl<'de> Deserialize<'de> for GroupOrGrowth {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct FieldVisitor;

        impl Visitor<'_> for FieldVisitor {
            type Value = GroupOrGrowth;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("группу (строка) или рост (число)")
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> std::result::Result<Self::Value, E> {
                Ok(GroupOrGrowth::Group(value.to_owned()))
            }

            fn visit_string<E: serde::de::Error>(self, value: String) -> std::result::Result<Self::Value, E> {
                Ok(GroupOrGrowth::Group(value))
            }

            fn visit_i64<E: serde::de::Error>(self, _: i64) -> std::result::Result<Self::Value, E> {
                Ok(GroupOrGrowth::Growth)
            }

            fn visit_u64<E: serde::de::Error>(self, _: u64) -> std::result::Result<Self::Value, E> {
                Ok(GroupOrGrowth::Growth)
            }
        }

        deserializer.deserialize_any(FieldVisitor)
    }
}

impl<'de> Deserialize<'de> for RawTop {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct RawTopVisitor;

        impl<'de> Visitor<'de> for RawTopVisitor {
            type Value = RawTop;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("объект процесса в строке ленты")
            }

            fn visit_map<A>(self, mut map: A) -> std::result::Result<RawTop, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut top = RawTop::default();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "pid" => top.pid = map.next_value::<Option<i32>>()?.unwrap_or(0),
                        "nm" | "name" => top.name = map.next_value::<Option<String>>()?.unwrap_or_default(),
                        "gr" | "group" => {
                            if let Some(GroupOrGrowth::Group(group)) = map.next_value::<Option<GroupOrGrowth>>()? {
                                top.group = Some(group);
                            }
                        }
                        "pa" | "parent" => top.parent = map.next_value()?,
                        "st" | "started_at" => top.started_at = map.next_value::<Option<u64>>()?.unwrap_or(0),
                        "me" | "mem" => top.mem = map.next_value::<Option<u64>>()?.unwrap_or(0),
                        "cu" | "cpu" => top.cpu = map.next_value::<Option<f32>>()?.unwrap_or(0.0),
                        "cw" | "cwd" => top.cwd = map.next_value()?,
                        "cm" | "cmd" => top.cmd = map.next_value::<Option<String>>()?.unwrap_or_default(),
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(top)
            }
        }

        deserializer.deserialize_map(RawTopVisitor)
    }
}

#[derive(Deserialize, Default)]
struct RawGroup {
    #[serde(default, rename = "nm", alias = "name")]
    name: String,
    #[serde(default, rename = "me", alias = "mem")]
    mem: u64,
    #[serde(default, rename = "cn", alias = "count")]
    count: u32,
}

#[derive(Deserialize, Default)]
struct RawGuard {
    #[serde(default, rename = "zo", alias = "zone")]
    zone: Option<String>,
}

fn pressure_rank(p: Pressure) -> u8 {
    match p {
        Pressure::Normal => 0,
        Pressure::Warning => 1,
        Pressure::Critical => 2,
    }
}

fn zone_rank(z: Option<&str>) -> u8 {
    match z {
        Some("red") => 2,
        Some("yellow") => 1,
        _ => 0,
    }
}

fn max_pressure(a: Pressure, b: Pressure) -> Pressure {
    if pressure_rank(a) >= pressure_rank(b) { a } else { b }
}

/// Размер бакета графика: не больше [`MAX_POINTS`] точек за период.
fn bucket_secs(span: u64) -> u64 {
    const STEPS: [u64; 10] = [5, 10, 30, 60, 120, 300, 600, 900, 1800, 3600];
    for s in STEPS {
        if span / s <= MAX_POINTS {
            return s;
        }
    }
    3600
}

/// Отчёт за последние `hours` часов (1…720).
pub fn report(hours: u32) -> HistoryReport {
    let hours = u64::from(hours.clamp(1, 24 * 30));
    let now = crate::collect::unix_now();
    report_at(&log_path(), now.saturating_sub(hours * 3600), now)
}

/// Отчёт по конкретному файлу ленты за `[from, to]` — для тестов и разбора архивов.
pub fn report_at(path: &Path, from: u64, to: u64) -> HistoryReport {
    let mut report = HistoryReport {
        from,
        to,
        records: 0,
        generated_at: crate::collect::unix_now(),
        points: Vec::new(),
        episodes: Vec::new(),
        groups: Vec::new(),
        processes: Vec::new(),
        peaks: Vec::new(),
        events: Vec::new(),
    };
    let Ok(file) = std::fs::File::open(path) else {
        return report;
    };
    let span = to.saturating_sub(from).max(1);
    let bucket = bucket_secs(span);
    let mut points: BTreeMap<u64, PointAcc> = BTreeMap::new();
    let mut groups: HashMap<String, GroupAgg> = HashMap::new();
    let mut procs: HashMap<(i32, u64, String), ProcAgg> = HashMap::new();
    let mut peaks: Vec<HistoryPeak> = Vec::new();
    let mut episode: Option<EpisodeAcc> = None;

    let reader = BufReader::with_capacity(64 * 1024, file);
    for line in reader.lines() {
        let Ok(line) = line else { continue };
        if line.trim().is_empty() {
            continue;
        }
        // Быстрый путь: новая лента пишет `ts` первым полем, старые строки разбираем целиком.
        if let Some(ts) = prefix_ts(&line)
            && (ts < from || ts > to)
        {
            continue;
        }
        let Ok(rec) = serde_json::from_str::<RawRecord>(&line) else { continue };
        if rec.ts < from || rec.ts > to || rec.ts == 0 {
            continue;
        }
        report.records += 1;
        for ev in &rec.events {
            report.events.push(HistoryEvent { ts: rec.ts, text: ev.clone() });
        }
        let zone = rec.guard.as_ref().and_then(|g| g.zone.as_deref()).filter(|z| *z != "green").map(str::to_string);
        let zone_r = zone_rank(zone.as_deref());
        let top0 = rec.top.first();
        let top_name = top0.map(|t| t.name.clone());
        let top_group = top0.map(|t| t.group.clone().unwrap_or_else(|| t.name.clone()));
        let top_mem = top0.map_or(0, |t| t.mem);
        let top_cmd = top0.map(|t| t.cmd.clone()).unwrap_or_default();

        // Точка графика: бакет.
        let key = rec.ts / bucket * bucket;
        let p = points.entry(key).or_insert_with(|| PointAcc {
            t: rec.ts,
            used_max: 0,
            used_sum: 0,
            used_n: 0,
            swap_max: 0,
            compressed_max: 0,
            available_min: 255,
            pressure: Pressure::Normal,
            disk_free_min: u64::MAX,
            best_used: 0,
            top_name: None,
            top_group: None,
            top_mem: 0,
        });
        p.t = p.t.max(rec.ts);
        p.used_max = p.used_max.max(rec.used);
        p.used_sum = p.used_sum.saturating_add(rec.used);
        p.used_n += 1;
        p.swap_max = p.swap_max.max(rec.swap_used);
        p.compressed_max = p.compressed_max.max(rec.compressed);
        p.available_min = p.available_min.min(rec.available_pct);
        p.pressure = max_pressure(p.pressure, rec.pressure);
        if let Some(df) = rec.disk_free {
            p.disk_free_min = p.disk_free_min.min(df);
        }
        if rec.used >= p.best_used {
            p.best_used = rec.used;
            p.top_name = top_name.clone();
            p.top_group = top_group.clone();
            p.top_mem = top_mem;
        }

        // Группы и процессы.
        if !rec.groups.is_empty() {
            for g in &rec.groups {
                if g.name.is_empty() {
                    continue;
                }
                let a = groups.entry(g.name.clone()).or_default();
                a.samples += 1;
                a.sum = a.sum.saturating_add(g.mem);
                if g.count > 0 {
                    a.max_count = Some(a.max_count.map_or(g.count, |c| c.max(g.count)));
                }
                if g.mem >= a.peak_mem {
                    a.peak_mem = g.mem;
                    a.peak_ts = rec.ts;
                }
            }
        } else {
            // Старые записи: группы считаем по топу процессов.
            let mut by_group: HashMap<&str, u64> = HashMap::new();
            for t in &rec.top {
                let g = t.group.as_deref().unwrap_or(&t.name);
                *by_group.entry(g).or_default() += t.mem;
            }
            for (name, mem) in by_group {
                let a = groups.entry(name.to_string()).or_default();
                a.samples += 1;
                a.sum = a.sum.saturating_add(mem);
                if mem >= a.peak_mem {
                    a.peak_mem = mem;
                    a.peak_ts = rec.ts;
                }
            }
        }
        for t in &rec.top {
            let key = (t.pid, t.started_at, t.name.clone());
            let a = procs.entry(key).or_insert_with(|| ProcAgg {
                pid: t.pid,
                name: t.name.clone(),
                group: t.group.clone().unwrap_or_else(|| t.name.clone()),
                parent: None,
                cwd: None,
                cmd: String::new(),
                peak_mem: 0,
                peak_ts: rec.ts,
                max_cpu: 0.0,
                samples: 0,
                first_ts: rec.ts,
            });
            a.samples += 1;
            a.first_ts = a.first_ts.min(rec.ts);
            a.max_cpu = a.max_cpu.max(t.cpu);
            if let Some(g) = &t.group {
                a.group = g.clone();
            }
            if let Some(parent) = &t.parent {
                a.parent = Some(parent.clone());
            }
            if let Some(cwd) = &t.cwd {
                a.cwd = Some(cwd.clone());
            }
            if !t.cmd.is_empty() {
                a.cmd = t.cmd.clone();
            }
            if t.mem >= a.peak_mem {
                a.peak_mem = t.mem;
                a.peak_ts = rec.ts;
            }
        }

        // Пики.
        peaks.push(HistoryPeak {
            ts: rec.ts,
            pressure: rec.pressure,
            zone: zone.clone(),
            used: rec.used,
            swap_used: rec.swap_used,
            compressed: rec.compressed,
            available_pct: rec.available_pct,
            disk_free: rec.disk_free,
            top_name: top_name.clone(),
            top_group: top_group.clone(),
            top_mem,
            top_cmd: top_cmd.clone(),
        });

        // Эпизоды: давление выше нормы, зона сторожа или совсем мало доступной памяти.
        let hot = rec.pressure != Pressure::Normal || zone_r > 0 || rec.available_pct <= 10;
        if hot {
            let gap = episode.as_ref().is_some_and(|e| rec.ts.saturating_sub(e.last_ts) > 1800);
            if episode.is_none() || gap {
                if let Some(prev) = episode.take() {
                    report.episodes.push(prev.finish());
                }
                episode = Some(EpisodeAcc::new(rec.ts));
            }
            if let Some(e) = episode.as_mut() {
                e.push(
                    rec.ts,
                    rec.pressure,
                    zone.as_deref(),
                    rec.used,
                    rec.swap_used,
                    rec.available_pct,
                    top_name,
                    top_mem,
                );
            }
        } else if let Some(prev) = episode.take() {
            report.episodes.push(prev.finish());
        }
    }
    if let Some(prev) = episode {
        report.episodes.push(prev.finish());
    }

    report.points = points
        .into_values()
        .map(|p| HistorySample {
            t: p.t,
            used_max: p.used_max,
            used_avg: p.used_sum / p.used_n.max(1),
            swap_max: p.swap_max,
            compressed_max: p.compressed_max,
            available_min: if p.available_min == 255 { 0 } else { p.available_min },
            pressure: p.pressure,
            disk_free_min: if p.disk_free_min == u64::MAX { None } else { Some(p.disk_free_min) },
            top_name: p.top_name,
            top_group: p.top_group,
            top_mem: p.top_mem,
        })
        .collect();

    report.groups = {
        let mut v: Vec<HistoryGroup> = groups
            .into_iter()
            .map(|(name, a)| HistoryGroup {
                name,
                peak_mem: a.peak_mem,
                peak_ts: a.peak_ts,
                avg_mem: a.sum / a.samples.max(1),
                max_count: a.max_count,
                samples: a.samples,
            })
            .collect();
        v.sort_by_key(|g| std::cmp::Reverse(g.peak_mem));
        v.truncate(12);
        v
    };

    report.processes = {
        let mut v: Vec<HistoryProcess> = procs
            .into_values()
            .map(|a| HistoryProcess {
                pid: a.pid,
                name: a.name,
                group: a.group,
                parent: a.parent,
                cwd: a.cwd,
                cmd: a.cmd,
                peak_mem: a.peak_mem,
                peak_ts: a.peak_ts,
                max_cpu: a.max_cpu,
                samples: a.samples,
                first_ts: a.first_ts,
            })
            .collect();
        v.sort_by_key(|p| std::cmp::Reverse(p.peak_mem));
        v.truncate(15);
        v
    };

    peaks.sort_by_key(|p| {
        std::cmp::Reverse((pressure_rank(p.pressure), zone_rank(p.zone.as_deref()), p.used.max(p.swap_used), p.ts))
    });
    peaks.truncate(10);
    report.peaks = peaks;
    report
}

/// ГБ·ч одной строки рейтинга: имя и пик памяти для подписи.
#[derive(Debug, Clone)]
pub struct GbHourRow {
    /// Имя группы или процесса.
    pub name: String,
    /// pid — для процесса, `None` — для группы.
    pub pid: Option<i32>,
    /// Интеграл памяти по времени, ГБ·ч.
    pub gb_hours: f64,
    /// Пик памяти за окно, байт.
    pub peak_mem: u64,
    /// Строка запуска (укороченная); для групп пусто.
    pub cmd: String,
}

/// Шаг ленты, дальше которого разрыв не засчитывается в интеграл (сон/выключение монитора).
const GBH_MAX_STEP: u64 = 3600;

/// Топ групп и процессов по ГБ·ч за окно — интеграл памяти по времени, для HTML-отчёта.
///
/// Записи читаются потоково, память каждой записи относится к интервалу до предыдущей
/// (разрыв дольше [`GBH_MAX_STEP`] не засчитывается). Группы старых записей (без `groups`)
/// восстанавливаются по топу процессов — тем же правилом, что в [`report_at`].
pub fn gb_hours(path: &Path, from: u64, to: u64) -> (Vec<GbHourRow>, Vec<GbHourRow>) {
    let Ok(file) = std::fs::File::open(path) else { return (Vec::new(), Vec::new()) };
    let mut groups: HashMap<String, (f64, u64)> = HashMap::new();
    let mut procs: HashMap<(i32, u64, String), (f64, u64, String)> = HashMap::new();
    let mut prev_ts: Option<u64> = None;
    let reader = BufReader::with_capacity(64 * 1024, file);
    for line in reader.lines() {
        let Ok(line) = line else { continue };
        if let Some(ts) = prefix_ts(&line)
            && (ts < from || ts > to)
        {
            continue;
        }
        let Ok(rec) = serde_json::from_str::<RawRecord>(&line) else { continue };
        if rec.ts < from || rec.ts > to || rec.ts == 0 {
            continue;
        }
        let dt = prev_ts.map_or(0, |prev| (rec.ts.saturating_sub(prev)).min(GBH_MAX_STEP)) as f64;
        prev_ts = Some(rec.ts);
        if dt == 0.0 {
            continue;
        }
        let add = |acc: &mut (f64, u64), mem: u64| {
            acc.0 += mem as f64 * dt / 3600.0 / 1_073_741_824.0;
            acc.1 = acc.1.max(mem);
        };
        if !rec.groups.is_empty() {
            for g in &rec.groups {
                if g.name.is_empty() {
                    continue;
                }
                let acc = groups.entry(g.name.clone()).or_default();
                add(acc, g.mem);
            }
        } else {
            let mut by_group: HashMap<&str, u64> = HashMap::new();
            for t in &rec.top {
                let g = t.group.as_deref().unwrap_or(&t.name);
                *by_group.entry(g).or_default() += t.mem;
            }
            for (name, mem) in by_group {
                let acc = groups.entry(name.to_string()).or_default();
                add(acc, mem);
            }
        }
        for t in &rec.top {
            let key = (t.pid, t.started_at, t.name.clone());
            let acc = procs.entry(key).or_default();
            acc.0 += t.mem as f64 * dt / 3600.0 / 1_073_741_824.0;
            acc.1 = acc.1.max(t.mem);
            if !t.cmd.is_empty() {
                acc.2 = t.cmd.clone();
            }
        }
    }
    let finish = |map: HashMap<String, (f64, u64)>| -> Vec<GbHourRow> {
        let mut v: Vec<GbHourRow> = map
            .into_iter()
            .map(|(name, (gb, peak))| GbHourRow { name, pid: None, gb_hours: gb, peak_mem: peak, cmd: String::new() })
            .collect();
        v.sort_by(|a, b| b.gb_hours.total_cmp(&a.gb_hours));
        v
    };
    let groups_out = finish(groups);
    let mut procs_out: Vec<GbHourRow> = procs
        .into_iter()
        .map(|((pid, _, name), (gb, peak, cmd))| GbHourRow { name, pid: Some(pid), gb_hours: gb, peak_mem: peak, cmd })
        .collect();
    procs_out.sort_by(|a, b| b.gb_hours.total_cmp(&a.gb_hours));
    (groups_out, procs_out)
}

/// `ts` из начала новой строки ленты: `{"ts":123,...`.
fn prefix_ts(line: &str) -> Option<u64> {
    let rest = line.strip_prefix("{\"ts\":")?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() { None } else { digits.parse().ok() }
}

struct PointAcc {
    t: u64,
    used_max: u64,
    used_sum: u64,
    used_n: u64,
    swap_max: u64,
    compressed_max: u64,
    available_min: u8,
    pressure: Pressure,
    disk_free_min: u64,
    best_used: u64,
    top_name: Option<String>,
    top_group: Option<String>,
    top_mem: u64,
}

#[derive(Default)]
struct GroupAgg {
    peak_mem: u64,
    peak_ts: u64,
    sum: u64,
    max_count: Option<u32>,
    samples: u64,
}

struct ProcAgg {
    pid: i32,
    name: String,
    group: String,
    parent: Option<String>,
    cwd: Option<String>,
    cmd: String,
    peak_mem: u64,
    peak_ts: u64,
    max_cpu: f32,
    samples: u64,
    first_ts: u64,
}

struct EpisodeAcc {
    from: u64,
    last_ts: u64,
    pressure: Pressure,
    zone: Option<String>,
    peak_used: u64,
    peak_swap: u64,
    peak_available: u8,
    peak_ts: u64,
    top_name: Option<String>,
    top_mem: u64,
    samples: u64,
    /// Ключ тяжести лучшей записи эпизода: давление, зона, занято, своп.
    best_key: (u8, u8, u64, u64),
}

impl EpisodeAcc {
    fn new(ts: u64) -> Self {
        Self {
            from: ts,
            last_ts: ts,
            pressure: Pressure::Normal,
            zone: None,
            peak_used: 0,
            peak_swap: 0,
            peak_available: 255,
            peak_ts: ts,
            top_name: None,
            top_mem: 0,
            samples: 0,
            best_key: (0, 0, 0, 0),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push(
        &mut self,
        ts: u64,
        pressure: Pressure,
        zone: Option<&str>,
        used: u64,
        swap: u64,
        available: u8,
        top_name: Option<String>,
        top_mem: u64,
    ) {
        self.last_ts = ts;
        self.samples += 1;
        self.pressure = max_pressure(self.pressure, pressure);
        if zone_rank(zone) > zone_rank(self.zone.as_deref()) {
            self.zone = zone.map(str::to_string);
        }
        // Пик эпизода — самая тяжёлая запись: давление, зона, затем занятая память.
        let key = (pressure_rank(pressure), zone_rank(zone), used, swap);
        if key >= self.best_key {
            self.best_key = key;
            self.peak_used = used;
            self.peak_swap = swap;
            self.peak_available = available;
            self.peak_ts = ts;
            self.top_name = top_name;
            self.top_mem = top_mem;
        }
    }

    fn finish(self) -> HistoryEpisode {
        HistoryEpisode {
            from: self.from,
            to: self.last_ts,
            pressure: self.pressure,
            zone: self.zone,
            peak_used: self.peak_used,
            peak_swap: self.peak_swap,
            peak_available: if self.peak_available == 255 { 0 } else { self.peak_available },
            peak_ts: self.peak_ts,
            top_name: self.top_name,
            top_mem: self.top_mem,
            samples: self.samples,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_log(name: &str, lines: &[String]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rmon-timeline-test-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("timeline.jsonl");
        std::fs::write(&path, lines.join("\n") + "\n").unwrap();
        path
    }

    #[test]
    fn reads_old_and_new_records_into_report() {
        let old = r#"{"available_pct":60,"compressed":100,"guard":{"zone":"green"},"pressure":"normal","swap_used":0,"top":[{"pid":1,"name":"node","mem":50,"cmd":"node a"}],"ts":1000,"used":300}"#.to_string();
        let warm = r#"{"available_pct":25,"disk_free":5000,"groups":[{"name":"node","mem":700,"count":4}],"guard":{"zone":"yellow"},"pressure":"warning","swap_used":200,"top":[{"pid":2,"started_at":90,"name":"node","group":"node","parent":"zsh","cwd":"/p","mem":700,"cpu":40,"cmd":"node tests"}],"ts":1060,"used":900,"v":2}"#.to_string();
        let crit = r#"{"available_pct":5,"disk_free":4000,"groups":[{"name":"Google Chrome (headless)","mem":800,"count":6}],"guard":{"zone":"red"},"pressure":"critical","swap_used":900,"top":[{"pid":3,"started_at":95,"name":"Google Chrome","group":"Google Chrome (headless)","parent":"node","cwd":"/t","mem":800,"cpu":12,"cmd":"--headless=new"}],"ts":1120,"used":1200,"v":2}"#.to_string();
        let calm = r#"{"available_pct":70,"guard":{"zone":"green"},"pressure":"normal","swap_used":0,"top":[],"ts":1180,"used":400,"v":2}"#.to_string();
        let path = temp_log("report", &[old, warm, crit, calm]);
        let r = report_at(&path, 900, 1300);
        assert_eq!(r.records, 4);
        assert_eq!(r.points.len(), 4);
        assert_eq!(r.points[1].pressure, Pressure::Warning);
        assert_eq!(r.points[2].pressure, Pressure::Critical);
        assert_eq!(r.points[2].available_min, 5);
        assert_eq!(r.points[2].disk_free_min, Some(4000));
        assert_eq!(r.points[2].top_name.as_deref(), Some("Google Chrome"));
        assert_eq!(r.points[2].top_group.as_deref(), Some("Google Chrome (headless)"));
        assert_eq!(r.episodes.len(), 1);
        let e = &r.episodes[0];
        assert_eq!((e.from, e.to, e.samples), (1060, 1120, 2));
        assert_eq!(e.pressure, Pressure::Critical);
        assert_eq!(e.zone.as_deref(), Some("red"));
        assert_eq!(e.peak_used, 1200);
        assert_eq!(e.peak_swap, 900);
        assert_eq!(e.peak_ts, 1120);
        assert_eq!(e.top_name.as_deref(), Some("Google Chrome"));
        assert_eq!(r.groups[0].name, "Google Chrome (headless)");
        assert_eq!(r.groups[0].peak_mem, 800);
        assert_eq!(r.groups[1].name, "node");
        assert_eq!(r.groups[1].peak_mem, 700);
        assert_eq!(r.groups[1].samples, 2, "старая запись без groups учтена по топу процессов");
        assert_eq!(r.groups[1].avg_mem, 375);
        let old_node = r.processes.iter().find(|p| p.pid == 1).expect("старый процесс есть в отчёте");
        assert_eq!(old_node.group, "node", "без group берётся имя процесса");
        assert_eq!(old_node.parent, None);
        assert_eq!(old_node.cwd, None);
        assert_eq!(old_node.peak_mem, 50);
        assert_eq!(r.processes[0].name, "Google Chrome");
        assert_eq!(r.processes[0].group, "Google Chrome (headless)");
        assert_eq!(r.processes[0].cwd.as_deref(), Some("/t"));
        assert_eq!(r.processes[0].max_cpu, 12.0);
        assert_eq!(r.processes[1].name, "node");
        assert_eq!(r.peaks[0].pressure, Pressure::Critical);
        assert_eq!(r.peaks[0].zone.as_deref(), Some("red"));
        assert_eq!(r.peaks[0].top_name.as_deref(), Some("Google Chrome"));
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn reads_v3_short_keys() {
        let short = r#"{"v":3,"ts":1000,"pr":"warning","av":40,"us":900,"swu":200,"cp":100,"df":5000,"tp":[{"pid":2,"pp":1,"nm":"node","gr":"node","st":90,"me":700,"cu":40,"th":8,"cm":"node tests"}],"gr":[{"nm":"node","me":700,"cn":4}],"gd":{"zo":"yellow"}}"#.to_string();
        let rec: RawRecord = serde_json::from_str(&short).unwrap();
        assert_eq!(rec.ts, 1000);
        assert_eq!(rec.pressure, Pressure::Warning);
        assert_eq!(rec.available_pct, 40);
        assert_eq!(rec.used, 900);
        assert_eq!(rec.swap_used, 200);
        assert_eq!(rec.compressed, 100);
        assert_eq!(rec.disk_free, Some(5000));
        assert_eq!(rec.top[0].name, "node");
        assert_eq!(rec.top[0].started_at, 90);
        assert_eq!(rec.top[0].mem, 700);
        assert_eq!(rec.groups[0].count, 4);
        assert_eq!(rec.guard.as_ref().unwrap().zone.as_deref(), Some("yellow"));

        // Сводка по v3-записи читается тем же кодом, что и по старым.
        let path = temp_log("v3", &[short]);
        let r = report_at(&path, 900, 1300);
        assert_eq!(r.records, 1);
        assert_eq!(r.points[0].pressure, Pressure::Warning);
        assert_eq!(r.groups[0].name, "node");
        assert_eq!(r.groups[0].max_count, Some(4));
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn old_records_have_no_fake_count_or_disk() {
        // v1: нет groups (счётчика процессов) и нет поля диска.
        let old = r#"{"ts":1000,"pressure":"normal","available_pct":60,"used":300,"top":[{"pid":1,"name":"node","mem":50},{"pid":2,"name":"node","mem":40}]}"#.to_string();
        let path = temp_log("old-null", &[old]);
        let r = report_at(&path, 900, 1300);
        let v = serde_json::to_value(&r).unwrap();
        assert!(v["groups"][0]["max_count"].is_null(), "старая запись без groups: число процессов неизвестно");
        assert!(v["points"][0]["disk_free_min"].is_null(), "старая запись без диска: поле отсутствует");
        assert!(v["peaks"][0]["disk_free"].is_null(), "пик без диска: поле отсутствует");
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn fresh_record_reports_real_count_and_disk() {
        let fresh = r#"{"ts":1100,"pressure":"normal","available_pct":50,"used":500,"disk_free":7000,"groups":[{"name":"node","mem":700,"count":4}],"top":[{"pid":1,"started_at":10,"name":"node","group":"node","mem":700}]}"#.to_string();
        let path = temp_log("fresh-fields", &[fresh]);
        let r = report_at(&path, 900, 1300);
        assert_eq!(r.groups[0].max_count, Some(4));
        assert_eq!(r.points[0].disk_free_min, Some(7000));
        assert_eq!(r.peaks[0].disk_free, Some(7000));
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn single_record_episode_is_a_spike() {
        let hot = r#"{"ts":1000,"pressure":"critical","available_pct":5,"used":900,"swap_used":100}"#.to_string();
        let path = temp_log("spike", &[hot]);
        let r = report_at(&path, 900, 1300);
        assert_eq!(r.episodes.len(), 1);
        let e = &r.episodes[0];
        assert_eq!(e.samples, 1);
        assert_eq!(e.from, e.to, "разовая запись — нулевой интервал");
        assert_eq!(crate::fmt::episode_duration(e.from, e.to, e.samples), "разовый всплеск");
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn buckets_and_filters_by_window() {
        assert_eq!(bucket_secs(24 * 3600), 120);
        assert_eq!(bucket_secs(120 * 3600), 600);
        let lines: Vec<String> = (0..100)
            .map(|i| format!("{{\"ts\":{},\"pressure\":\"normal\",\"used\":{}}}", 10_000 + i * 60, 100 + i))
            .collect();
        let path = temp_log("window", &lines);
        let r = report_at(&path, 10_000, 10_000 + 99 * 60);
        assert_eq!(r.records, 100);
        assert_eq!(r.points.len(), 100, "редкие записи не склеиваются");
        assert!(r.points.iter().all(|p| p.t >= 10_000));
        let r = report_at(&path, 10_000 + 50 * 60, 10_000 + 100 * 60);
        assert_eq!(r.records, 50);
        assert!(r.episodes.is_empty());
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn broken_lines_and_empty_file_are_tolerated() {
        let good =
            r#"{"ts":1000,"pressure":"normal","available_pct":60,"used":300,"top":[{"pid":1,"name":"node","mem":50}]}"#
                .to_string();
        let lines = vec![
            String::new(),
            "not json".to_string(),
            "{\"ts\":1001,\"used\":".to_string(),
            r#"{"ts":"1002","used":400}"#.to_string(),
            good,
        ];
        let path = temp_log("broken", &lines);
        let r = report_at(&path, 900, 1300);
        assert_eq!(r.records, 1, "битые строки пропущены, валидная прочитана");
        assert_eq!(r.points.len(), 1);
        assert_eq!(r.points[0].available_min, 60);
        assert_eq!(r.processes[0].name, "node");
        std::fs::write(&path, "").unwrap();
        let r = report_at(&path, 900, 1300);
        assert_eq!(r.records, 0, "пустая лента — пустой отчёт");
        assert!(
            r.points.is_empty()
                && r.episodes.is_empty()
                && r.groups.is_empty()
                && r.processes.is_empty()
                && r.peaks.is_empty()
        );
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn missing_file_is_empty_report() {
        let r = report_at(Path::new("/nonexistent/rmon/timeline.jsonl"), 1, 2);
        assert_eq!(r.records, 0);
        assert!(r.points.is_empty() && r.peaks.is_empty());
    }

    #[test]
    fn legacy_v3_growth_under_group_key_keeps_record_and_group() {
        // v3 писал группу и рост одним ключом `gr`: строка — группа, число — рост.
        // Читатель обязан взять группу и не отбрасывать всю запись.
        let legacy = r#"{"v":3,"ts":1000,"pr":"warning","av":40,"us":900,"swu":200,"cp":100,"df":5000,"tp":[{"pid":2,"pp":1,"nm":"node","gr":"node","pa":"zsh","st":90,"me":700,"cu":40,"th":8,"cw":"/p","cm":"node tests","gr":-12345}],"gr":[{"nm":"node","me":700,"cn":4}],"gd":{"zo":"yellow"}}"#;
        let rec: RawRecord = serde_json::from_str(legacy).unwrap();
        assert_eq!(rec.top[0].group.as_deref(), Some("node"));
        assert_eq!(rec.top[0].mem, 700);
        let path = temp_log("v3-growth-collision", &[legacy.to_string()]);
        let r = report_at(&path, 900, 1300);
        assert_eq!(r.records, 1, "запись v3 с ростом памяти читается");
        assert_eq!(r.points[0].top_group.as_deref(), Some("node"));
        assert_eq!(r.processes[0].group, "node");
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn encoded_record_uses_unique_keys_and_reads_back() {
        let proc = ProcessInfo {
            pid: 2,
            ppid: 1,
            name: "node".into(),
            exe: Some("/usr/bin/node".into()),
            args: vec!["node".into(), "tests".into()],
            uid: 501,
            footprint: Some(700),
            rss: 600,
            cpu_pct: 4.0,
            threads: 8,
            state: crate::model::ProcState::default(),
            started_at: 90,
            app_group: "node".into(),
        };
        let snap =
            Snapshot { taken_at: 1000, system: crate::model::SystemMemory::default(), processes: vec![proc.clone()] };
        let dash = Dashboard {
            taken_at: 1000,
            system: crate::model::SystemMemory::default(),
            host: HostStats::default(),
            degraded: false,
            history: Vec::new(),
            groups: Vec::new(),
            processes: Vec::new(),
            suspects: Vec::new(),
        };
        let mut extras = RecordExtras::default();
        extras.growths.insert((2, 90), 12_345);
        let line = encode_record(&dash, &snap, &[&proc], &HashMap::new(), HostStats::default(), None, &extras);
        let value: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["v"], RECORD_V);
        let encoded_top = value["tp"][0].as_object().unwrap();
        assert_eq!(encoded_top["gr"], "node", "группа процесса");
        assert_eq!(encoded_top["gw"], 12_345, "рост памяти — отдельным ключом");
        let path = temp_log("encoded-v4", &[line]);
        let r = report_at(&path, 900, 1300);
        assert_eq!(r.records, 1, "свежая запись читается отчётом");
        assert_eq!(r.points[0].top_group.as_deref(), Some("node"));
        assert_eq!(r.processes[0].group, "node");
        assert_eq!(r.processes[0].peak_mem, 700);
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }
}
