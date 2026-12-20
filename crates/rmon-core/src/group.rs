//! Группировка процессов по приложению.
//!
//! Процесс внутри `/Applications/X.app/...` (или любого другого `X.app`) относится к «X».
//! Хелперы получают имя родительского приложения: «Google Chrome Helper (Renderer)» →
//! «Google Chrome», «M Code Desktop Helper» → «M Code Desktop». Прочее живёт под своим именем.

use std::collections::{HashMap, VecDeque};

use crate::model::ProcessInfo;

/// Хелперы приложений, у которых `.app` не видно в пути (запущены из фреймворка или обёртки).
const NAME_ALIASES: &[(&str, &str)] = &[
    ("Google Chrome Helper", "Google Chrome"),
    ("M Code Desktop Helper", "M Code Desktop"),
    ("M Code Helper", "M Code Desktop"),
    ("Claude Helper", "Claude"),
    ("Code Helper", "Visual Studio Code"),
    ("Slack Helper", "Slack"),
    ("Telegram Helper", "Telegram"),
];

/// Сессии Claude Code: бинарь `claude` (в том числе внутри `claude-code/<версия>/claude.app`
/// приложения Claude) — отдельная группа, не путать с приложением «Claude».
const CLAUDE_CODE: &str = "Claude Code";

/// Суффикс группы автоматизированного браузера без окна: «Google Chrome (headless)».
pub const HEADLESS_SUFFIX: &str = " (headless)";

const BROWSER_GROUPS: &[&str] =
    &["Google Chrome", "Chromium", "Brave Browser", "Microsoft Edge", "Vivaldi", "Opera", "Yandex", "Arc"];

/// Запущен ли браузер без окна (автоматизация: M Code, Puppeteer, Playwright, тесты).
pub fn is_headless_browser_args(args: &[String]) -> bool {
    args.iter().any(|a| a == "--headless" || a.starts_with("--headless="))
}

fn is_browser_group(group: &str) -> bool {
    BROWSER_GROUPS.contains(&group) || group == "Google Chrome for Testing"
}

/// Имя приложения для процесса: `X.app` из пути, иначе имя процесса.
pub fn app_group(name: &str, exe: Option<&str>) -> String {
    if name == "claude" || exe.and_then(bundle_stem) == Some("claude") {
        return CLAUDE_CODE.to_string();
    }
    if let Some(stem) = exe.and_then(bundle_stem) {
        return canonical_bundle_name(stem).to_string();
    }
    let name = name.trim();
    for (prefix, group) in NAME_ALIASES {
        if name.starts_with(prefix) {
            return (*group).to_string();
        }
    }
    if name.is_empty() { "неизвестный".to_string() } else { name.to_string() }
}

/// Имя приложения с учётом аргументов: headless-браузер получает свою группу,
/// чтобы автоматизация не выглядела как открытый пользователем Chrome.
pub fn app_group_with_args(name: &str, exe: Option<&str>, args: &[String]) -> String {
    let base = app_group(name, exe);
    let is_headless_binary = name.to_ascii_lowercase().contains("headless");
    if (is_headless_binary || is_headless_browser_args(args)) && is_browser_group(&base) {
        format!("{base}{HEADLESS_SUFFIX}")
    } else {
        base
    }
}

/// Пометить хелперы headless-браузера той же группой, что и главный процесс:
/// у хелперов аргумента `--headless` уже нет, но в снимке видна цепочка родителей.
pub fn mark_headless_browsers(processes: &mut [ProcessInfo]) {
    let mut roots: Vec<(i32, String)> = Vec::new();
    for p in processes.iter() {
        let is_root = is_headless_browser_args(&p.args)
            || (p.name.to_ascii_lowercase().contains("headless") && is_browser_group(&p.app_group));
        if !is_root {
            continue;
        }
        let base = p.app_group.strip_suffix(HEADLESS_SUFFIX).unwrap_or(&p.app_group);
        if !is_browser_group(base) {
            continue;
        }
        roots.push((p.pid, format!("{base}{HEADLESS_SUFFIX}")));
    }
    if roots.is_empty() {
        return;
    }
    let base_group: HashMap<i32, String> = processes.iter().map(|p| (p.pid, p.app_group.clone())).collect();
    let mut children: HashMap<i32, Vec<i32>> = HashMap::new();
    for p in processes.iter() {
        children.entry(p.ppid).or_default().push(p.pid);
    }
    let mut marked: HashMap<i32, String> = HashMap::new();
    let mut queue: VecDeque<(i32, String)> = VecDeque::new();
    for (pid, group) in roots {
        // pid мог переиспользоваться внутри снимка — последний владелец важнее.
        marked.insert(pid, group.clone());
        queue.push_back((pid, group));
    }
    while let Some((pid, group)) = queue.pop_front() {
        let Some(kids) = children.get(&pid) else { continue };
        let base = group.strip_suffix(HEADLESS_SUFFIX).unwrap_or(&group).to_string();
        for &kid in kids {
            if marked.contains_key(&kid) {
                continue;
            }
            if base_group.get(&kid).is_some_and(|g| g == &base || g == &group) {
                marked.insert(kid, group.clone());
                queue.push_back((kid, group.clone()));
            }
        }
    }
    for p in processes.iter_mut() {
        if let Some(g) = marked.get(&p.pid) {
            p.app_group = g.clone();
        }
    }
}

/// То же по готовому процессу.
pub fn app_group_for(process: &ProcessInfo) -> String {
    if process.app_group.is_empty() {
        app_group_with_args(&process.name, process.exe.as_deref(), &process.args)
    } else {
        process.app_group.clone()
    }
}

/// Имя приложения из пути: первый (самый внешний) компонент `*.app` в пути.
pub fn bundle_stem(path: &str) -> Option<&str> {
    for component in path.split('/') {
        if let Some(stem) = component.strip_suffix(".app").or_else(|| component.strip_suffix(".APP"))
            && !stem.is_empty()
        {
            return Some(stem);
        }
    }
    None
}

/// Путь лежит внутри бандла приложения.
pub fn in_app_bundle(path: &str) -> bool {
    bundle_stem(path).is_some()
}

fn canonical_bundle_name(stem: &str) -> &str {
    let stem = trim_version_suffix(stem);
    match stem.find(" Helper") {
        Some(idx) => stem[..idx].trim_end(),
        None => stem,
    }
}

fn trim_version_suffix(stem: &str) -> &str {
    let Some(idx) = stem.rfind(' ') else {
        return stem;
    };
    let tail = &stem[idx + 1..];
    if !tail.is_empty()
        && tail.chars().all(|c| c.is_ascii_digit() || c == '.')
        && tail.chars().any(|c| c.is_ascii_digit())
    {
        stem[..idx].trim_end()
    } else {
        stem
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_app_from_bundle_path() {
        assert_eq!(
            app_group("Google Chrome", Some("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome")),
            "Google Chrome"
        );
        assert_eq!(app_group("Telegram", Some("/Applications/Telegram.app/Contents/MacOS/Telegram")), "Telegram");
    }

    #[test]
    fn helpers_belong_to_parent_app() {
        assert_eq!(
            app_group(
                "Google Chrome Helper (Renderer)",
                Some(
                    "/Applications/Google Chrome.app/Contents/Frameworks/Google Chrome Framework.framework/Versions/140.0/Helpers/Google Chrome Helper (Renderer).app/Contents/MacOS/Google Chrome Helper (Renderer)"
                )
            ),
            "Google Chrome"
        );
        assert_eq!(
            app_group(
                "M Code Desktop Helper (Renderer)",
                Some(
                    "/Applications/M Code Desktop.app/Contents/Frameworks/M Code Desktop Helper (Renderer).app/Contents/MacOS/M Code Desktop Helper (Renderer)"
                )
            ),
            "M Code Desktop"
        );
        assert_eq!(app_group("M Code Desktop Helper (GPU)", None), "M Code Desktop");
    }

    #[test]
    fn strips_version_from_bundle_name() {
        assert_eq!(app_group("X", Some("/Applications/M Code Desktop 1.4.2.app/Contents/MacOS/x")), "M Code Desktop");
    }

    #[test]
    fn falls_back_to_process_name() {
        assert_eq!(app_group("node", Some("/opt/homebrew/Cellar/node/25/bin/node")), "node");
        assert_eq!(app_group("claude", None), "Claude Code");
        assert_eq!(
            app_group(
                "claude",
                Some("/Users/u/Library/Application Support/Claude/claude-code/2.1.3/claude.app/Contents/MacOS/claude")
            ),
            "Claude Code",
            "CLI-сессии — не приложение Claude"
        );
        assert_eq!(app_group("Claude", Some("/Applications/Claude.app/Contents/MacOS/Claude")), "Claude");
        assert_eq!(app_group("", None), "неизвестный");
    }

    #[test]
    fn headless_browser_gets_own_group() {
        let headless =
            vec!["/Applications/Google Chrome.app/Contents/MacOS/Google Chrome".to_string(), "--headless=new".into()];
        assert_eq!(
            app_group_with_args(
                "Google Chrome",
                Some("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
                &headless
            ),
            "Google Chrome (headless)"
        );
        let normal = vec!["/Applications/Google Chrome.app/Contents/MacOS/Google Chrome".to_string()];
        assert_eq!(
            app_group_with_args(
                "Google Chrome",
                Some("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
                &normal
            ),
            "Google Chrome"
        );
        // Electron-приложение с флагами отладки не становится headless-браузером.
        let mcode = vec!["--remote-debugging-port=9222".to_string()];
        assert_eq!(
            app_group_with_args(
                "M Code Desktop",
                Some("/Applications/M Code Desktop.app/Contents/MacOS/M Code"),
                &mcode
            ),
            "M Code Desktop"
        );
    }

    #[test]
    fn headless_helpers_inherit_parent_group() {
        use crate::model::{ProcState, ProcessInfo};
        let mk = |pid: i32, ppid: i32, name: &str, group: &str, args: &[&str]| ProcessInfo {
            pid,
            ppid,
            name: name.into(),
            exe: Some(format!("/Applications/Google Chrome.app/Contents/MacOS/{name}")),
            args: args.iter().map(|s| s.to_string()).collect(),
            uid: 501,
            footprint: Some(10),
            rss: 10,
            cpu_pct: 0.0,
            threads: 1,
            state: ProcState::Sleeping,
            started_at: 1,
            app_group: group.into(),
        };
        let mut procs = vec![
            mk(10, 1, "Google Chrome", "Google Chrome", &["--headless=new"]),
            mk(11, 10, "Google Chrome Helper", "Google Chrome", &["--type=renderer"]),
            mk(12, 11, "Google Chrome Helper", "Google Chrome", &["--type=gpu"]),
            mk(13, 1, "Google Chrome", "Google Chrome", &[]),
        ];
        mark_headless_browsers(&mut procs);
        assert_eq!(procs[0].app_group, "Google Chrome (headless)");
        assert_eq!(procs[1].app_group, "Google Chrome (headless)");
        assert_eq!(procs[2].app_group, "Google Chrome (headless)");
        assert_eq!(procs[3].app_group, "Google Chrome", "обычный Chrome не затронут");
    }

    #[test]
    fn headless_ppids_cycle_does_not_loop_forever() {
        use crate::model::{ProcState, ProcessInfo};
        let mk = |pid: i32, ppid: i32, args: &[&str]| ProcessInfo {
            pid,
            ppid,
            name: "Google Chrome".into(),
            exe: Some("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome".into()),
            args: args.iter().map(|s| s.to_string()).collect(),
            uid: 501,
            footprint: Some(10),
            rss: 10,
            cpu_pct: 0.0,
            threads: 1,
            state: ProcState::Sleeping,
            started_at: 1,
            app_group: "Google Chrome".into(),
        };
        // В живой системе цикла ppid быть не может, но битый/синтетический снимок
        // не должен вешать сбор: отмеченные pid повторно в очередь не идут.
        let mut procs = vec![mk(10, 11, &["--headless=new"]), mk(11, 10, &["--type=renderer"])];
        mark_headless_browsers(&mut procs);
        assert_eq!(procs[0].app_group, "Google Chrome (headless)");
        assert_eq!(procs[1].app_group, "Google Chrome (headless)");
    }

    #[test]
    fn sees_bundles_anywhere() {
        assert_eq!(bundle_stem("/Users/x/Applications/Foo.app/Contents/MacOS/Foo"), Some("Foo"));
        assert_eq!(bundle_stem("/usr/bin/yes"), None);
        assert!(in_app_bundle("/System/Library/CoreServices/Finder.app/Contents/MacOS/Finder"));
    }
}
