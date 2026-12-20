//! Настоящие значки приложений с диска: .app → .icns → PNG → data URL.
//!
//! Значок приложения читается из его бандла один раз и кладётся в кэш
//! (`~/Library/Caches/rmon/icons`), поэтому повторные обновления окна не
//! трогают диск. Конвертация — системным `sips`, без сторонних крейтов:
//! приложение монитора не должно тянуть зависимости ради картинок.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

/// Потолок кэша значков: в памяти и на диске держим не больше этого числа записей.
const CACHE_MAX_ENTRIES: usize = 256;

/// Счётчик для уникального имени временного файла на каждый вызов [`build`].
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Временный файл в каталоге кэша; удаляется при выходе из любого пути `build`
/// (успех, провал `sips`, ошибка чтения).
struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Готовые data URL в памяти (FIFO с вытеснением): окно спрашивает значок группы на каждое обновление.
struct Memo {
    map: HashMap<String, Option<String>>,
    order: VecDeque<String>,
}

static MEMO: Mutex<Option<Memo>> = Mutex::new(None);

/// Значок приложения, которому принадлежит исполняемый файл.
/// `None` — бандла нет, .icns не нашёлся или `sips` не смог сконвертировать.
pub fn icon_data_url(exe: &str) -> Option<String> {
    let bundle = bundle_of(exe)?;
    if !bundle.is_dir() {
        return None;
    }
    let key = cache_key(&bundle);
    if let Some(hit) = memo_get(&key) {
        return hit;
    }
    let url = build(&bundle, &key);
    memo_put(&key, url.clone());
    url
}

fn memo_get(key: &str) -> Option<Option<String>> {
    let guard = MEMO.lock().ok()?;
    guard.as_ref()?.map.get(key).cloned()
}

fn memo_put(key: &str, url: Option<String>) {
    let Ok(mut guard) = MEMO.lock() else { return };
    let memo = guard.get_or_insert_with(|| Memo { map: HashMap::new(), order: VecDeque::new() });
    if memo.map.contains_key(key) {
        memo.map.insert(key.to_string(), url);
        return;
    }
    memo.map.insert(key.to_string(), url);
    memo.order.push_back(key.to_string());
    while memo.order.len() > CACHE_MAX_ENTRIES {
        if let Some(oldest) = memo.order.pop_front() {
            memo.map.remove(&oldest);
        }
    }
}

/// `/Applications/Foo.app/Contents/MacOS/Foo` → `/Applications/Foo.app`.
/// Чистый разбор пути: существование бандла проверяет вызывающий.
fn bundle_of(exe: &str) -> Option<PathBuf> {
    let mut path = PathBuf::new();
    for part in Path::new(exe).components() {
        path.push(part.as_os_str());
        if part.as_os_str().to_string_lossy().ends_with(".app") {
            return Some(path);
        }
    }
    None
}

/// Ключ кэша: имя бандла плюс время изменения — обновлённое приложение
/// получает новый файл, старый не подмешивается.
fn cache_key(bundle: &Path) -> String {
    let name = bundle.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let stamp = fs::metadata(bundle)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut slug = String::with_capacity(name.len());
    for c in name.chars() {
        slug.push(if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' });
    }
    format!("{slug}-{stamp}")
}

fn cache_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join("Library/Caches/rmon/icons"))
}

fn build(bundle: &Path, key: &str) -> Option<String> {
    let dir = cache_dir()?;
    build_into(&dir, bundle, key)
}

fn build_into(dir: &Path, bundle: &Path, key: &str) -> Option<String> {
    let cached = dir.join(format!("{key}.txt"));
    if let Ok(text) = fs::read_to_string(&cached) {
        return (!text.is_empty()).then_some(text);
    }

    let icns = best_icns(bundle)?;
    fs::create_dir_all(dir).ok()?;
    // Уникальное имя на каждый вызов: два параллельных `build` одного ключа
    // не делят один промежуточный файл и не удаляют его друг у друга.
    let unique = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let png = TempFile(dir.join(format!("{key}.{}.{}.png", std::process::id(), unique)));
    let ok = Command::new("/usr/bin/sips")
        .args(["-s", "format", "png", "-Z", "64"])
        .arg(&icns)
        .arg("--out")
        .arg(&png.0)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !ok {
        return None;
    }
    let bytes = fs::read(&png.0).ok()?;
    let url = format!("data:image/png;base64,{}", base64(&bytes));
    // Итоговый `.txt` — атомарно: временный файл + rename, чтобы параллельный
    // читатель не увидел оборванную запись.
    let tmp_txt = TempFile(dir.join(format!("{key}.{}.{}.tmp", std::process::id(), unique)));
    fs::write(&tmp_txt.0, &url).ok()?;
    fs::rename(&tmp_txt.0, &cached).ok()?;
    prune_cache(dir);
    Some(url)
}

/// Держит кэш значков в пределах [`CACHE_MAX_ENTRIES`]: удаляет самые старые `.txt`.
///
/// Промежуточные `.png` не трогает: их пишет и тут же удаляет [`build`], а чистка
/// чужого `.png` в разгар конвертации гоняла бы с параллельным `build`.
fn prune_cache(dir: &Path) {
    let mut txt: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("txt") {
            continue;
        }
        if let Ok(meta) = fs::metadata(&path) {
            txt.push((meta.modified().unwrap_or(UNIX_EPOCH), path));
        }
    }
    if txt.len() <= CACHE_MAX_ENTRIES {
        return;
    }
    txt.sort_by_key(|(t, _)| *t);
    let excess = txt.len() - CACHE_MAX_ENTRIES;
    for (_, path) in txt.into_iter().take(excess) {
        let _ = fs::remove_file(path);
    }
}

/// Значок бандла: сперва `<Имя>.icns`, иначе самый крупный .icns в Resources.
fn best_icns(bundle: &Path) -> Option<PathBuf> {
    let res = bundle.join("Contents/Resources");
    let own = bundle.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let named = res.join(format!("{own}.icns"));
    if named.is_file() {
        return Some(named);
    }
    let mut best: Option<(u64, PathBuf)> = None;
    for entry in fs::read_dir(&res).ok()? {
        let path = entry.ok()?.path();
        if path.extension().and_then(|e| e.to_str()) != Some("icns") {
            continue;
        }
        let size = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        if best.as_ref().map(|(s, _)| size > *s).unwrap_or(true) {
            best = Some((size, path));
        }
    }
    best.map(|(_, p)| p)
}

/// Base64 без сторонних крейтов: значок — единственное, что здесь кодируется.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { ALPHABET[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { ALPHABET[n as usize & 63] as char } else { '=' });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundle_is_found_by_app_component() {
        assert_eq!(bundle_of("/Applications/Foo.app/Contents/MacOS/Foo"), Some(PathBuf::from("/Applications/Foo.app")));
        assert_eq!(
            bundle_of("/Applications/Bar.app/Contents/Frameworks/Bar Helper.app/Contents/MacOS/Bar Helper"),
            Some(PathBuf::from("/Applications/Bar.app"))
        );
        assert_eq!(bundle_of("/usr/bin/ssh"), None);
        assert_eq!(bundle_of("/opt/homebrew/bin/node"), None);
    }

    #[test]
    fn base64_matches_reference_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn cache_key_is_filesystem_safe() {
        let key = cache_key(Path::new("/Applications/Google Chrome.app"));
        assert!(key.starts_with("Google_Chrome-"));
        assert!(!key.contains('/'));
    }

    fn memo_clear() {
        *MEMO.lock().unwrap() = None;
    }

    #[test]
    fn memo_evicts_oldest_and_overwrites_existing() {
        memo_clear();
        // Значок, которого нет на диске, тоже запоминается и не пересчитывается.
        memo_put("missing", None);
        assert_eq!(memo_get("missing"), Some(None));
        memo_put("missing", Some("url".to_string()));
        assert_eq!(memo_get("missing"), Some(Some("url".to_string())));

        for i in 0..(CACHE_MAX_ENTRIES + 10) {
            memo_put(&format!("key-{i}"), Some(format!("url-{i}")));
        }
        assert!(memo_get("key-0").is_none());
        assert!(memo_get("key-9").is_none());
        assert_eq!(memo_get("key-10"), Some(Some("url-10".to_string())));
        assert_eq!(
            memo_get(&format!("key-{}", CACHE_MAX_ENTRIES + 9)),
            Some(Some(format!("url-{}", CACHE_MAX_ENTRIES + 9)))
        );
    }

    #[test]
    fn prune_caps_txt_count_and_leaves_non_txt() {
        let dir = std::env::temp_dir().join(format!("rmon-icons-prune-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for i in 0..(CACHE_MAX_ENTRIES + 5) {
            fs::write(dir.join(format!("icon-{i:04}.txt")), "url").unwrap();
        }
        fs::write(dir.join("stray.png"), "bytes").unwrap();
        prune_cache(&dir);

        let mut txt = 0;
        let mut png = 0;
        for entry in fs::read_dir(&dir).unwrap().flatten() {
            match entry.path().extension().and_then(|e| e.to_str()) {
                Some("txt") => txt += 1,
                Some("png") => png += 1,
                _ => {}
            }
        }
        assert_eq!(txt, CACHE_MAX_ENTRIES);
        assert_eq!(png, 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn temp_file_removed_on_drop() {
        let dir = std::env::temp_dir().join(format!("rmon-icons-drop-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("x.png");
        fs::write(&p, "bytes").unwrap();
        {
            let _t = TempFile(p.clone());
            assert!(p.exists());
        }
        assert!(!p.exists(), "Drop должен удалить временный файл");
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn build_into_failure_leaves_no_png() {
        let dir = std::env::temp_dir().join(format!("rmon-icons-build-fail-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let bundle = dir.join("Bogus.app");
        fs::create_dir_all(bundle.join("Contents/Resources")).unwrap();
        fs::write(bundle.join("Contents/Resources/Bogus.icns"), b"not-an-icns").unwrap();
        assert_eq!(build_into(&dir, &bundle, "Bogus-123"), None);
        let leftover = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .any(|e| matches!(e.path().extension().and_then(|e| e.to_str()), Some("png") | Some("tmp")));
        assert!(!leftover, "провал конвертации не должен оставлять .png/.tmp");
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn build_into_parallel_same_key_both_succeed() {
        let dir = std::env::temp_dir().join(format!("rmon-icons-build-par-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let icns_src = Path::new(env!("CARGO_MANIFEST_DIR")).join("icons/icon.icns");
        let bundle = dir.join("Foo.app");
        fs::create_dir_all(bundle.join("Contents/Resources")).unwrap();
        fs::copy(&icns_src, bundle.join("Contents/Resources/Foo.icns")).unwrap();

        let (b1, b2) = (bundle.clone(), bundle.clone());
        let (d1, d2) = (dir.clone(), dir.clone());
        let t1 = std::thread::spawn(move || build_into(&d1, &b1, "Foo-123"));
        let t2 = std::thread::spawn(move || build_into(&d2, &b2, "Foo-123"));
        assert!(t1.join().unwrap().is_some(), "первый поток должен получить значок");
        assert!(t2.join().unwrap().is_some(), "второй поток должен получить значок");
        let leftover = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .any(|e| matches!(e.path().extension().and_then(|e| e.to_str()), Some("png") | Some("tmp")));
        assert!(!leftover, "не должно остаться промежуточных .png/.tmp");
        let _ = fs::remove_dir_all(&dir);
    }
}
