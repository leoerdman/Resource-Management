//! Журналы: действия rmon (`actions.jsonl`) и события сторожа памяти (`guard.jsonl`).

use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::config;
use crate::error::{Error, Result};

/// Путь журнала действий — см. [`config::actions_log`].
pub fn actions_path() -> PathBuf {
    config::actions_log()
}

/// Дописать строку в журнал действий.
pub fn append_action(entry: &serde_json::Value) -> Result<()> {
    let path = actions_path();
    append_retained(&path, &entry.to_string()).map_err(|e| Error::journal(&path, e))
}

/// Как часто проверять, не пора ли выбросить старые записи (потоковое чтение журнала).
const PRUNE_CHECK_EVERY: u64 = 10 * 60;

/// Дописать строку JSONL в журнал с хранением по времени ([`config::LogsConfig`]).
///
/// Каждая строка — объект с полем `ts` (unix-секунды). Записи старше `retention_hours`
/// выбрасываются при дозаписи не чаще раза в 10 минут на журнал; если файл перерос
/// `max_mb`, выбрасываются самые старые записи
/// до половины предела. Перезапись атомарная (временный файл + rename).
pub fn append_retained(path: &Path, line: &str) -> std::io::Result<()> {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex};
    static CHECKED: LazyLock<Mutex<HashMap<PathBuf, u64>>> = LazyLock::new(Default::default);

    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let now = crate::collect::unix_now();
    let due = {
        let mut checked = CHECKED.lock().unwrap_or_else(|e| e.into_inner());
        let last = checked.get(path).copied().unwrap_or(0);
        let due = now.saturating_sub(last) >= PRUNE_CHECK_EVERY;
        if due {
            checked.insert(path.to_path_buf(), now);
        }
        due
    };
    if due {
        let logs = config::global().logs.clone();
        let cutoff = now.saturating_sub(logs.retention_hours.max(1).saturating_mul(3600));
        let max_bytes = logs.max_mb.max(1).saturating_mul(1024 * 1024);
        // Перезапись и дозапись идут под exclusive-lock одного lock-файла.
        // Иначе строка, добавленная между чтением журнала и rename, окажется в старом inode
        // и будет потеряна. Чужую чистку не ждём дважды: попадём под её lock на дозаписи.
        if let Some(_lock) = try_prune_lock(path)? {
            prune_locked(path, cutoff, max_bytes)?;
        }
    }
    let _append_lock = append_lock(path)?;
    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(f, "{line}")
}

fn lock_file(path: &Path) -> std::io::Result<fs::File> {
    let name = path
        .file_name()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "у журнала нет имени файла"))?
        .to_string_lossy();
    let lock = path.with_file_name(format!("{name}.lock"));
    OpenOptions::new().create(true).truncate(false).write(true).open(lock)
}

/// Exclusive-lock дозаписи: писатели не перемешивают строки и все ждут чистку.
fn append_lock(path: &Path) -> std::io::Result<fs::File> {
    let f = lock_file(path)?;
    f.lock()?;
    Ok(f)
}

/// Попытка взять exclusive-lock чистки; `None` — её уже держит другой процесс.
fn try_prune_lock(path: &Path) -> std::io::Result<Option<fs::File>> {
    let f = lock_file(path)?;
    match f.try_lock() {
        Ok(()) => Ok(Some(f)),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(e)) => Err(e),
    }
}

/// Exclusive-lock чистки: новые дозаписи ждут, пока перезапись закончится.
fn prune_lock(path: &Path) -> std::io::Result<fs::File> {
    let f = lock_file(path)?;
    f.lock()?;
    Ok(f)
}

/// Время записи из JSONL-строки. Число `ts` пишется первым полем, поэтому сначала
/// читаем префикс без разбора всего JSON; остальное — запасной путь для старых записей.
fn line_ts(line: &str) -> Option<u64> {
    let head = line.get(..line.len().min(96)).unwrap_or(line);
    if let Some(rest) = head.strip_prefix("{\"ts\":") {
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        if !digits.is_empty() {
            return digits.parse().ok();
        }
    }
    #[derive(Deserialize)]
    struct Ts {
        ts: Option<u64>,
    }
    serde_json::from_str::<Ts>(line).ok()?.ts
}

fn keep_line(line: &str, cutoff: u64) -> bool {
    !line.trim().is_empty() && line_ts(line).is_none_or(|ts| ts >= cutoff)
}

/// Пройти по строкам файла потоково, не поднимая его в память целиком.
fn for_each_line(path: &Path, mut f: impl FnMut(&str) -> std::io::Result<()>) -> std::io::Result<()> {
    use std::io::BufRead;
    let mut reader = std::io::BufReader::with_capacity(64 * 1024, fs::File::open(path)?);
    let mut buf = Vec::with_capacity(1024);
    loop {
        buf.clear();
        let n = reader.read_until(b'\n', &mut buf)?;
        if n == 0 {
            return Ok(());
        }
        let line = String::from_utf8_lossy(&buf);
        let line = line.strip_suffix('\n').unwrap_or(&line);
        let line = line.strip_suffix('\r').unwrap_or(line);
        f(line)?;
    }
}

/// Выбросить записи старше `cutoff`; если файл больше `max_bytes` — самые старые
/// сверх половины предела. Память — буфер на строку, перезапись атомарная и согласованная
/// с дозаписью через `<имя>.lock`.
pub fn prune(path: &Path, cutoff: u64, max_bytes: u64) -> std::io::Result<()> {
    let _lock = prune_lock(path)?;
    prune_locked(path, cutoff, max_bytes)
}

/// Тело чистки под уже взятым exclusive-lock.
fn prune_locked(path: &Path, cutoff: u64, max_bytes: u64) -> std::io::Result<()> {
    use std::io::{BufWriter, Write};
    let Ok(meta) = fs::metadata(path) else {
        return Ok(());
    };
    let cap_size = meta.len() > max_bytes;
    // Сканируем файл целиком даже когда первая строка битая или без даты: такая строка
    // сохраняется, но не должна навсегда блокировать чистку остального журнала.
    let mut kept_bytes: u64 = 0;
    let mut dropped_old = false;
    for_each_line(path, |line| {
        if keep_line(line, cutoff) {
            kept_bytes += line.len() as u64 + 1;
        } else {
            dropped_old = true;
        }
        Ok(())
    })?;
    if !dropped_old && !cap_size {
        return Ok(());
    }
    // Если файл перерос предел — отбрасываем самые старые из оставшихся до половины предела.
    let mut skip_kept = 0usize;
    if cap_size {
        let target = max_bytes / 2;
        let mut left = kept_bytes;
        if left > target {
            let mut done = false;
            for_each_line(path, |line| {
                if done || !keep_line(line, cutoff) {
                    return Ok(());
                }
                left = left.saturating_sub(line.len() as u64 + 1);
                skip_kept += 1;
                done = left <= target;
                Ok(())
            })?;
        }
    }
    let tmp = path.with_extension(format!("jsonl.tmp.{}", std::process::id()));
    let result = (|| -> std::io::Result<()> {
        let mut out = BufWriter::with_capacity(64 * 1024, fs::File::create(&tmp)?);
        let mut seen_kept = 0usize;
        for_each_line(path, |line| {
            if !keep_line(line, cutoff) {
                return Ok(());
            }
            seen_kept += 1;
            if seen_kept <= skip_kept {
                return Ok(());
            }
            out.write_all(line.as_bytes())?;
            out.write_all(b"\n")
        })?;
        out.flush()?;
        drop(out);
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Откуда запись.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, rename = "JournalSource")]
pub enum Source {
    /// Действия rmon.
    #[serde(rename = "rmon")]
    Rmon,
    /// Сторож памяти rmon.
    #[serde(rename = "guard")]
    Guard,
}

/// Запись журнала для человека.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct JournalEntry {
    /// Источник.
    pub source: Source,
    /// Время, unix-секунды.
    #[ts(type = "number | null")]
    pub ts: Option<u64>,
    /// Одна строка по-русски.
    pub text: String,
    /// Исходная запись.
    #[ts(type = "unknown")]
    pub raw: serde_json::Value,
}

/// Последние `limit` записей всех журналов (действия rmon и сторож), новые сверху.
pub fn read_recent(limit: usize) -> Vec<JournalEntry> {
    let mut out: Vec<JournalEntry> = actions_recent(limit).into_iter().chain(guard_recent(limit)).collect();
    out.sort_by_key(|e| std::cmp::Reverse(e.ts));
    out.truncate(limit);
    out
}

/// Последние `limit` записей журнала действий rmon, новые сверху.
pub fn actions_recent(limit: usize) -> Vec<JournalEntry> {
    tail_lines(&actions_path(), limit)
        .into_iter()
        .map(|raw| JournalEntry { source: Source::Rmon, ts: raw["ts"].as_u64(), text: action_text(&raw), raw })
        .collect()
}

/// Последние `limit` событий сторожа памяти rmon, новые сверху.
pub fn guard_recent(limit: usize) -> Vec<JournalEntry> {
    crate::guard::runner::read_events(limit)
        .into_iter()
        .map(|ev| JournalEntry {
            source: Source::Guard,
            ts: Some(ev.ts),
            text: ev.text(),
            raw: serde_json::to_value(&ev).unwrap_or_default(),
        })
        .collect()
}

/// Последняя смена зоны сторожа (событие `ev = "zone"`) — текущая зона.
/// Зона лежит в `raw["zone"]` (`green` / `yellow` / `red`), причина — в `raw["why"]`.
/// `None` — журнала нет или среди последних событий нет смены зоны.
pub fn last_guard_zone() -> Option<JournalEntry> {
    guard_recent(ZONE_LOOKBACK).into_iter().find(|e| e.raw["ev"] == "zone")
}

/// Сколько последних событий просматривать в поисках смены зоны.
const ZONE_LOOKBACK: usize = 200;

/// Последние `limit` записей JSONL файла в порядке файла (старые → новые).
pub(crate) fn tail_values(path: &Path, limit: usize) -> Vec<serde_json::Value> {
    tail_lines(path, limit)
}

/// Последние `limit` строк JSON файла в порядке файла. Файл читается с конца кусками,
/// а не целиком: журнал сторожа за неделю — мегабайты.
fn tail_lines(path: &Path, limit: usize) -> Vec<serde_json::Value> {
    if limit == 0 {
        return Vec::new();
    }
    let Ok(mut f) = fs::File::open(path) else { return Vec::new() };
    let Ok(len) = f.seek(SeekFrom::End(0)) else { return Vec::new() };
    let mut chunk: u64 = 64 * 1024;
    loop {
        let start = len.saturating_sub(chunk);
        let mut buf = Vec::with_capacity((len - start) as usize);
        if f.seek(SeekFrom::Start(start)).is_err() || f.read_to_end(&mut buf).is_err() {
            return Vec::new();
        }
        let text = String::from_utf8_lossy(&buf);
        // Первая строка куска, начатого не с начала файла, может быть обрезана.
        let skip = usize::from(start > 0);
        let lines: Vec<&str> = text.lines().skip(skip).filter(|l| !l.trim().is_empty()).collect();
        if lines.len() >= limit || start == 0 {
            let first = lines.len().saturating_sub(limit);
            return lines[first..].iter().filter_map(|l| serde_json::from_str(l).ok()).collect();
        }
        chunk = chunk.saturating_mul(4);
    }
}

fn action_text(v: &serde_json::Value) -> String {
    let who = v["requested_by"].as_str().unwrap_or("?");
    let name = v["name"].as_str().unwrap_or("?");
    let pid = v["pid"].as_i64().unwrap_or(0);
    if let Some(err) = v["error"].as_str() {
        return format!("[{who}] отказ: {err}");
    }
    let what = if v["dry_run"].as_bool() == Some(true) {
        "проба снятия"
    } else if v["exited"].as_bool() == Some(true) {
        "снят"
    } else {
        "не завершился"
    };
    let freed = v["reclaimed"].as_u64().unwrap_or(0);
    format!("[{who}] {name} ({pid}) {what}, {}", crate::fmt::bytes(freed))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_log(name: &str, body: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rmon-journal-test-{}-{name}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("events.jsonl");
        fs::write(&path, body).unwrap();
        path
    }

    #[test]
    fn reads_tail_in_file_order() {
        let mut body = String::new();
        // Больше одного куска чтения, чтобы проверить чтение с конца.
        for i in 0..3000 {
            body.push_str(&format!("{{\"ts\":{i},\"why\":\"норма {i}\",\"pad\":\"{}\"}}\n", "x".repeat(40)));
        }
        let path = temp_log("tail", &body);
        let got = tail_lines(&path, 3);
        assert_eq!(got.iter().map(|v| v["ts"].as_u64().unwrap()).collect::<Vec<_>>(), [2997, 2998, 2999]);
        assert!(tail_lines(&path, 0).is_empty());
        assert_eq!(tail_lines(&path, 10_000).len(), 3000);
        assert!(tail_lines(&path.with_file_name("нет.jsonl"), 5).is_empty(), "нет файла — пусто");
    }

    #[test]
    fn line_ts_reads_prefix_and_sorted_json() {
        assert_eq!(line_ts(r#"{"ts":1797668125,"ev":"zone"}"#), Some(1797668125));
        assert_eq!(line_ts(r#"{"available_pct":60,"ts":42,"used":1}"#), Some(42));
        assert_eq!(line_ts(r#"{ "ts" : 43, "used":1}"#), Some(43));
        assert_eq!(line_ts("not json"), None);
        assert_eq!(line_ts(""), None);
        assert_eq!(line_ts(r#"{"ts":"44"}"#), None);
    }

    #[test]
    fn broken_first_line_does_not_stop_retention() {
        let now = 1_000_000u64;
        let body = format!(
            "битая строка без json\n{{\"ts\":{},\"n\":\"old\"}}\n{{\"ts\":{},\"n\":\"fresh\"}}\nручная пометка\n",
            now - 2 * 3600,
            now
        );
        let path = temp_log("broken-first", &body);
        super::prune(&path, now - 3600, 1 << 20).unwrap();
        let kept = std::fs::read_to_string(&path).unwrap();
        assert!(kept.contains("битая строка без json"), "битые строки не теряем");
        assert!(!kept.contains("\"n\":\"old\""), "старая валидная запись удалена даже после битой первой");
        assert!(kept.contains("\"n\":\"fresh\""));
        assert!(kept.contains("ручная пометка"));
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn empty_file_prunes_to_empty_file() {
        let path = temp_log("empty", "");
        super::prune(&path, 1_000_000, 1 << 20).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "");
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn prune_lock_excludes_second_prune() {
        let path = temp_log("lock", "{\"ts\":1}\n");
        let first = super::prune_lock(&path).unwrap();
        assert!(super::try_prune_lock(&path).unwrap().is_none(), "занятый lock не берётся повторно");
        drop(first);
        assert!(super::try_prune_lock(&path).unwrap().is_some(), "после освобождения lock доступен");
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn concurrent_appends_are_complete_lines() {
        let path = temp_log("concurrent", "");
        let mut handles = Vec::new();
        for writer in 0..4 {
            let path = path.clone();
            handles.push(std::thread::spawn(move || {
                for n in 0..50 {
                    let ts = crate::collect::unix_now();
                    append_retained(&path, &format!("{{\"ts\":{ts},\"writer\":{writer},\"n\":{n}}}")).unwrap();
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 200);
        assert!(
            lines.iter().all(|l| serde_json::from_str::<serde_json::Value>(l).is_ok()),
            "строки писателей не перемешались"
        );
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn prune_keeps_last_day_and_caps_size() {
        let dir = std::env::temp_dir().join(format!("rmon-prune-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("x.jsonl");
        let now = 1_000_000u64;
        let lines: Vec<String> = (0..48).map(|h| format!("{{\"ts\":{},\"n\":{h}}}", now - (47 - h) * 3600)).collect();
        std::fs::write(&file, lines.join("\n") + "\n").unwrap();
        super::prune(&file, now - 24 * 3600, 1 << 20).unwrap();
        let kept = std::fs::read_to_string(&file).unwrap();
        assert_eq!(kept.lines().count(), 25, "последние сутки включительно");
        assert!(kept.lines().next().unwrap().contains(&format!("{}", now - 24 * 3600)));
        super::prune(&file, 0, 200).unwrap();
        assert!(std::fs::metadata(&file).unwrap().len() <= 100, "предел размера — до половины");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn append_to_unwritable_parent_is_an_error_not_a_panic() {
        // ENOSPC/нет прав/битый путь: append_retained возвращает ошибку и не паникует,
        // а писатели (лента, журнал сторожа) её логируют и продолжают.
        let dir = std::env::temp_dir().join(format!("rmon-journal-enospc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, "file").unwrap();
        // Родитель журнала — обычный файл: create_dir_all не может пройти сквозь него.
        let path = blocker.join("events.jsonl");
        assert!(append_retained(&path, "{\"ts\":1}").is_err(), "запись в не-каталог — ошибка, не паника");
        std::fs::remove_dir_all(&dir).ok();
    }
}
