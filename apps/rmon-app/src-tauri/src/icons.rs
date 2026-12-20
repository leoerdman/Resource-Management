//! Настоящие значки приложений с диска: .app → .icns → PNG → data URL.
//!
//! Значок приложения читается из его бандла один раз и кладётся в кэш
//! (`~/Library/Caches/rmon/icons`), поэтому повторные обновления окна не
//! трогают диск. Конвертация — системным `sips`, без сторонних крейтов:
//! приложение монитора не должно тянуть зависимости ради картинок.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

/// Готовые data URL в памяти: окно спрашивает значок группы на каждое обновление.
static MEMO: Mutex<Option<HashMap<String, Option<String>>>> = Mutex::new(None);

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
    guard.as_ref()?.get(key).cloned()
}

fn memo_put(key: &str, url: Option<String>) {
    if let Ok(mut guard) = MEMO.lock() {
        guard.get_or_insert_with(HashMap::new).insert(key.to_string(), url);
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
    let cached = dir.join(format!("{key}.txt"));
    if let Ok(text) = fs::read_to_string(&cached) {
        return (!text.is_empty()).then_some(text);
    }

    let icns = best_icns(bundle)?;
    fs::create_dir_all(&dir).ok()?;
    let png = dir.join(format!("{key}.png"));
    let ok = Command::new("/usr/bin/sips")
        .args(["-s", "format", "png", "-Z", "64"])
        .arg(&icns)
        .arg("--out")
        .arg(&png)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !ok {
        return None;
    }
    let bytes = fs::read(&png).ok()?;
    let _ = fs::remove_file(&png);
    let url = format!("data:image/png;base64,{}", base64(&bytes));
    let _ = fs::write(&cached, &url);
    Some(url)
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
        assert_eq!(
            bundle_of("/Applications/Foo.app/Contents/MacOS/Foo"),
            Some(PathBuf::from("/Applications/Foo.app"))
        );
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
}
