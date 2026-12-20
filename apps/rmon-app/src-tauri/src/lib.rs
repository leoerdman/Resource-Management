//! Resource Monitor: склейка [`rmon_core`] с Tauri — окно (React), значок в строке меню,
//! сторож памяти, уведомления, автозапуск при входе.
//!
//! Сбор, анализ, политика, снятие, сторож и настройки — в `rmon-core`; здесь только доставка:
//! - сводка уходит в окно через [`Channel`] и только пока окно видно;
//! - значок обновляется, лишь когда изменилось то, что на нём видно (пересоздание меню и
//!   картинки каждые 2 с копит память в AppKit);
//! - события сторожа с `notice` становятся системными уведомлениями;
//! - автозапуск следует `[app] autostart` из `config.toml` — файл остаётся источником истины.

mod icons;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rmon_core::Pressure;
use rmon_core::analyze::Suspect;
use rmon_core::config::Config;
use rmon_core::fmt;
use rmon_core::guard::GuardMode;
use rmon_core::guard::runner::{GuardEvent, GuardStatus};
use rmon_core::journal::{self, JournalEntry};
use rmon_core::kill::{KillOutcome, KillRequest, Requester};
use rmon_core::monitor::{self, Dashboard, MonitorConfig, MonitorHandle, ProcessDetails};
use rmon_core::settings::{self, Settings};
use tauri::image::Image;
use tauri::ipc::Channel;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, Manager, WindowEvent};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};
use tauri_plugin_notification::NotificationExt;

/// Сколько подозреваемых в меню значка.
const TRAY_SUSPECTS: usize = 5;
/// Длина строки подозреваемого в меню.
const TRAY_LINE: usize = 80;
/// Аргумент, с которым приложение запускается при входе: окно не показывать.
const AUTOSTART_ARG: &str = "--autostart";

/// То, что видно на значке. Сравниваем с прошлым, чтобы не трогать AppKit зря.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct TrayView {
    pressure: Option<Pressure>,
    title: Option<String>,
    tooltip: String,
    lines: Vec<String>,
    guard_on: bool,
    guard_dry: bool,
    guard_note: Option<String>,
}

fn tray_line(s: &Suspect) -> String {
    let line = format!("{} — {}", fmt::bytes(s.reclaim), s.group_label.as_deref().unwrap_or(&s.reason));
    if line.chars().count() <= TRAY_LINE {
        line
    } else {
        line.chars().take(TRAY_LINE - 1).chain(std::iter::once('…')).collect()
    }
}

/// Состояние приложения.
#[derive(Default)]
struct AppState {
    monitor: Mutex<Option<MonitorHandle>>,
    /// Подписка окна на сводку.
    channel: Mutex<Option<Channel<Arc<Dashboard>>>>,
    tray: Mutex<TrayView>,
    /// Окно было видно на прошлом шаге — по смене видимости меняется темп сбора.
    visible: std::sync::atomic::AtomicBool,
}

impl AppState {
    fn monitor(&self) -> Result<MonitorHandle, String> {
        self.monitor
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| "монитор ещё не запущен".to_string())
    }
}

/// Окно на экране: показано и не свёрнуто в Dock (свёрнутому сводки и частый сбор не нужны).
fn window_visible(app: &AppHandle) -> bool {
    app.get_webview_window("main")
        .is_some_and(|w| w.is_visible().unwrap_or(false) && !w.is_minimized().unwrap_or(false))
}

/// Темп сбора: окно видно — раз в 2 с (живой интерфейс), скрыто — раз в 3 с (сторожу и значку хватает).
const TICK_VISIBLE: Duration = Duration::from_secs(2);
const TICK_HIDDEN: Duration = Duration::from_secs(3);

fn deliver(app: &AppHandle, d: &Arc<Dashboard>) {
    let state = app.state::<AppState>();
    update_tray(app, &state, Some(d));
    let visible = window_visible(app);
    if state.visible.swap(visible, std::sync::atomic::Ordering::Relaxed) != visible
        && let Ok(m) = state.monitor()
    {
        m.set_tick(if visible { TICK_VISIBLE } else { TICK_HIDDEN });
    }
    if !visible {
        return;
    }
    let channel = state.channel.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(ch) = channel
        && ch.send(d.clone()).is_err()
    {
        // Окно перезагрузилось — подписка умерла; новая придёт с `subscribe`.
        *state.channel.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

fn on_guard_event(app: &AppHandle, ev: &GuardEvent) {
    if let Some(n) = &ev.notice {
        let _ = app.notification().builder().title(format!("{} · {}", n.title, n.subtitle)).body(&n.body).show();
    }
    let state = app.state::<AppState>();
    update_tray(app, &state, None);
    if window_visible(app) {
        let _ = app.emit("rmon://guard", ev);
    }
}

/// Цвета иконки: три зоны дуги-спидометра и стрелка (дизайн-токены полосы C).
const ICON_GREEN: (u8, u8, u8) = (0x2B, 0xC4, 0x6B);
const ICON_YELLOW: (u8, u8, u8) = (0xFF, 0xC4, 0x00);
const ICON_RED: (u8, u8, u8) = (0xEE, 0x44, 0x44);
const ICON_WHITE: (u8, u8, u8) = (0xF0, 0xF2, 0xF5);

fn pressure_color(p: Pressure) -> (u8, u8, u8) {
    match p {
        Pressure::Normal => ICON_GREEN,
        Pressure::Warning => ICON_YELLOW,
        Pressure::Critical => ICON_RED,
    }
}

/// Значок строки меню: дуга-спидометр 180° со стрелкой, прозрачный фон.
/// Один глиф на оба режима — `arc`/`needle` задают template-чернила или цвет давления.
fn tray_glyph(n: u32, arc: (u8, u8, u8), needle: (u8, u8, u8)) -> Image<'static> {
    let nf = n as f32;
    let cx = 0.5 * nf;
    let cy = 0.6848 * nf;
    let rm = 0.3716 * nf;
    let half = 0.04085 * nf;
    let ri = rm - half;
    let ro = rm + half;
    let cap = half;
    let ang = 52.5f32.to_radians();
    let tip_r = 0.5525 * nf;
    let tip = (cx + tip_r * ang.cos(), cy - tip_r * ang.sin());
    let nw = 0.015625 * nf;
    let p180 = (cx - rm, cy);
    let p0 = (cx + rm, cy);

    const SS: u32 = 4;
    let mut px = Vec::with_capacity((n * n * 4) as usize);
    for y in 0..n {
        for x in 0..n {
            let mut arc_cov = 0u32;
            let mut needle_cov = 0u32;
            for sy in 0..SS {
                for sx in 0..SS {
                    let qx = x as f32 + (sx as f32 + 0.5) / SS as f32;
                    let qy = y as f32 + (sy as f32 + 0.5) / SS as f32;
                    if seg_dist(qx, qy, cx, cy, tip.0, tip.1) <= nw {
                        needle_cov += 1;
                        continue;
                    }
                    let dx = qx - cx;
                    let dy = qy - cy;
                    let r = (dx * dx + dy * dy).sqrt();
                    let in_band = qy <= cy && ri <= r && r <= ro;
                    let in_cap = dist(qx - p180.0, qy - p180.1) <= cap
                        || dist(qx - p0.0, qy - p0.1) <= cap;
                    if in_band || in_cap {
                        arc_cov += 1;
                    }
                }
            }
            let (r, g, b, a) = if needle_cov > 0 {
                (needle.0, needle.1, needle.2, needle_cov * 255 / (SS * SS))
            } else if arc_cov > 0 {
                (arc.0, arc.1, arc.2, arc_cov * 255 / (SS * SS))
            } else {
                (0, 0, 0, 0)
            };
            px.extend_from_slice(&[r, g, b, a as u8]);
        }
    }
    Image::new_owned(px, n, n)
}

/// Template-версия (чёрное на прозрачном): систему красит сама, `icon_as_template`.
fn tray_template() -> Image<'static> {
    tray_glyph(44, (0, 0, 0), (0, 0, 0))
}

/// Цветная версия: дуга в цвет текущего давления, стрелка белая.
fn tray_pressure(p: Pressure) -> Image<'static> {
    tray_glyph(44, pressure_color(p), ICON_WHITE)
}

fn seg_dist(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let vx = bx - ax;
    let vy = by - ay;
    let wx = px - ax;
    let wy = py - ay;
    let c1 = vx * wx + vy * wy;
    if c1 <= 0.0 {
        return dist(px - ax, py - ay);
    }
    let c2 = vx * vx + vy * vy;
    if c2 <= c1 {
        return dist(px - bx, py - by);
    }
    let t = c1 / c2;
    dist(px - (ax + t * vx), py - (ay + t * vy))
}

fn dist(dx: f32, dy: f32) -> f32 {
    (dx * dx + dy * dy).sqrt()
}

/// Пересчитать видимое на значке. `d = None` — изменилось только состояние сторожа.
fn update_tray(app: &AppHandle, state: &AppState, d: Option<&Dashboard>) {
    let mut cur = state.tray.lock().unwrap_or_else(|e| e.into_inner());
    let mut next = cur.clone();
    let cfg = rmon_core::config::global();
    if let Some(d) = d {
        let used = fmt::bytes(d.system.used);
        next.pressure = Some(d.system.pressure);
        next.title = cfg.app.tray_title.then(|| used.clone());
        next.tooltip = format!(
            "Давление {} · занято {} · своп {}",
            d.system.pressure.as_str(),
            used,
            fmt::bytes(d.system.swap_used)
        );
        next.lines = d.suspects.iter().take(TRAY_SUSPECTS).map(tray_line).collect();
    }
    if let Ok(m) = state.monitor()
        && let Some(g) = m.guard()
    {
        let st = g.status();
        next.guard_on = st.config.enabled;
        next.guard_dry = st.config.dry_run;
        next.guard_note = match st.mode {
            GuardMode::Standby(why) | GuardMode::Broken(why) => Some(why),
            _ => None,
        };
    }
    if *cur == next {
        return;
    }
    let Some(tray) = app.tray_by_id("main") else { return };
    if cur.pressure != next.pressure
        && let Some(p) = next.pressure
    {
        let _ = tray.set_icon_with_as_template(Some(tray_pressure(p)), false);
    }
    if cur.title != next.title {
        #[cfg(target_os = "macos")]
        let _ = tray.set_title(next.title.as_deref().or(Some("")));
    }
    if cur.tooltip != next.tooltip {
        let _ = tray.set_tooltip(Some(next.tooltip.as_str()));
    }
    let menu_changed = cur.lines != next.lines
        || cur.guard_on != next.guard_on
        || cur.guard_dry != next.guard_dry
        || cur.guard_note != next.guard_note;
    if menu_changed && let Ok(menu) = build_menu(app, &next) {
        let _ = tray.set_menu(Some(menu));
    }
    *cur = next;
}

fn build_menu(app: &AppHandle, v: &TrayView) -> tauri::Result<Menu<tauri::Wry>> {
    let menu = Menu::new(app)?;
    menu.append(&MenuItem::with_id(app, "open", "Открыть Resource Monitor", true, None::<&str>)?)?;
    menu.append(&PredefinedMenuItem::separator(app)?)?;
    menu.append(&CheckMenuItem::with_id(app, "guard", "Сторож памяти", true, v.guard_on, None::<&str>)?)?;
    menu.append(&CheckMenuItem::with_id(
        app,
        "guard_dry",
        "Режим пробы (только «убил бы»)",
        v.guard_on,
        v.guard_dry,
        None::<&str>,
    )?)?;
    if let Some(note) = &v.guard_note {
        let note: String = note.chars().take(TRAY_LINE).collect();
        menu.append(&MenuItem::with_id(app, "guard_note", format!("⚠︎ {note}"), true, None::<&str>)?)?;
    }
    menu.append(&PredefinedMenuItem::separator(app)?)?;
    if v.lines.is_empty() {
        menu.append(&MenuItem::with_id(app, "none", "Подозреваемых нет", false, None::<&str>)?)?;
    } else {
        menu.append(&MenuItem::with_id(app, "hdr", "Подозреваемые:", false, None::<&str>)?)?;
        for (i, line) in v.lines.iter().enumerate() {
            // Пункт открывает окно: снимать из меню нельзя — только через окно с подтверждением.
            menu.append(&MenuItem::with_id(app, format!("s{i}"), line, true, None::<&str>)?)?;
        }
    }
    menu.append(&PredefinedMenuItem::separator(app)?)?;
    menu.append(&MenuItem::with_id(app, "settings", "Настройки…", true, Some("CmdOrCtrl+,"))?)?;
    menu.append(&MenuItem::with_id(app, "quit", "Выйти", true, Some("CmdOrCtrl+Q"))?)?;
    Ok(menu)
}

fn show_main(app: &AppHandle, tab: Option<&str>) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
        if let Some(tab) = tab {
            let _ = app.emit("rmon://open-tab", tab);
        }
        // Пока окно было скрыто, сводки не уходили — отдаём свежую сразу.
        if let Ok(m) = app.state::<AppState>().monitor()
            && let Some(d) = m.dashboard()
        {
            deliver(app, &d);
        }
    }
}

fn toggle_guard(app: &AppHandle, enabled: Option<bool>, dry_run: Option<bool>) {
    let Ok(m) = app.state::<AppState>().monitor() else { return };
    if let Some(g) = m.guard()
        && let Err(e) = g.set(enabled, dry_run, None)
    {
        let _ =
            app.notification().builder().title("Resource Monitor").body(format!("Сторож не переключён: {e}")).show();
    }
    let state = app.state::<AppState>();
    update_tray(app, &state, None);
}

/// Применить `[app] autostart` к системе.
fn sync_autostart(app: &AppHandle, want: bool) -> Result<(), String> {
    let al = app.autolaunch();
    let have = al.is_enabled().unwrap_or(false);
    match (want, have) {
        (true, false) => al.enable().map_err(|e| format!("автозапуск не включился: {e}")),
        (false, true) => al.disable().map_err(|e| format!("автозапуск не выключился: {e}")),
        _ => Ok(()),
    }
}

// ------------------------------------------------------------------ команды окна

/// Подписка окна на сводку; сразу отдаёт последнюю.
#[tauri::command]
fn subscribe(state: tauri::State<'_, AppState>, channel: Channel<Arc<Dashboard>>) -> Result<(), String> {
    if let Some(d) = state.monitor()?.dashboard() {
        channel.send(d).map_err(|e| e.to_string())?;
    }
    *state.channel.lock().unwrap_or_else(|e| e.into_inner()) = Some(channel);
    Ok(())
}

/// Подробности процесса.
#[tauri::command]
async fn process_details(
    state: tauri::State<'_, AppState>,
    pid: i32,
    started_at: u64,
) -> Result<ProcessDetails, String> {
    let m = state.monitor()?;
    tauri::async_runtime::spawn_blocking(move || m.details(pid, Some(started_at)))
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("процесса {pid} уже нет"))
}

/// Снять процесс через защитный слой ядра.
#[tauri::command]
async fn kill_process(
    state: tauri::State<'_, AppState>,
    pid: i32,
    started_at: u64,
    confirm: bool,
    reason: String,
) -> Result<KillOutcome, String> {
    let m = state.monitor()?;
    let req = KillRequest {
        signal_term_grace: Duration::from_secs(5),
        confirm,
        requested_by: Requester::App,
        reason: if reason.trim().is_empty() { "из окна".into() } else { reason },
        dry_run: false,
    };
    tauri::async_runtime::spawn_blocking(move || m.kill(pid, Some(started_at), req))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

/// Снять несколько процессов сразу (группа брошенных копий): параллельно, одно обновление сводки.
/// Итоги — в порядке `targets`: успех или текст отказа.
#[tauri::command]
async fn kill_processes(
    state: tauri::State<'_, AppState>,
    targets: Vec<(i32, u64)>,
    confirm: bool,
    reason: String,
) -> Result<Vec<Result<KillOutcome, String>>, String> {
    let m = state.monitor()?;
    let req = KillRequest {
        signal_term_grace: Duration::from_secs(5),
        confirm,
        requested_by: Requester::App,
        reason: if reason.trim().is_empty() { "из окна, группой".into() } else { reason },
        dry_run: false,
    };
    tauri::async_runtime::spawn_blocking(move || {
        m.kill_many(&targets, &req).into_iter().map(|r| r.map_err(|e| e.to_string())).collect()
    })
    .await
    .map_err(|e| e.to_string())
}

/// Журналы rmon и сторожа, новые сверху.
#[tauri::command]
async fn read_journal() -> Vec<JournalEntry> {
    tauri::async_runtime::spawn_blocking(|| journal::read_recent(300)).await.unwrap_or_default()
}

/// История памяти за период (по умолчанию 5 суток): график, эпизоды, группы, процессы, пики.
#[tauri::command]
async fn read_history(hours: Option<u32>) -> Result<rmon_core::timeline::HistoryReport, String> {
    tauri::async_runtime::spawn_blocking(move || rmon_core::timeline::report(hours.unwrap_or(120)))
        .await
        .map_err(|e| e.to_string())
}

/// Настоящий значок приложения по пути его бинарника; `None` — рисовать монограмму.
#[tauri::command]
async fn app_icon(exe: String) -> Option<String> {
    tauri::async_runtime::spawn_blocking(move || icons::icon_data_url(&exe)).await.ok().flatten()
}

/// Состояние сторожа.
#[tauri::command]
fn guard_status(state: tauri::State<'_, AppState>) -> Result<GuardStatus, String> {
    state.monitor()?.guard().map(|g| g.status()).ok_or_else(|| "сторож не запущен".into())
}

/// Настройки из `config.toml`; `autostart` — как в системе сейчас.
/// Чтение файла и запрос автозапуска (launchctl) — вне главного потока.
#[tauri::command]
async fn get_settings(app: AppHandle) -> Result<Settings, String> {
    match tauri::async_runtime::spawn_blocking(move || -> Result<Settings, String> {
        let mut s = Settings::current().map_err(|e| e.to_string())?;
        if let Ok(on) = app.autolaunch().is_enabled() {
            s.app.autostart = on;
        }
        Ok(s)
    })
    .await
    {
        Ok(Ok(s)) => Ok(s),
        Ok(Err(e)) => {
            eprintln!("rmon: настройки не прочитаны: {e}");
            Err(e)
        }
        Err(e) => {
            eprintln!("rmon: настройки: {e}");
            Err(e.to_string())
        }
    }
}

/// Сохранить настройки и применить их сразу: сторож, пороги, значок, автозапуск.
/// Запись файла и переключение автозапуска — вне главного потока.
#[tauri::command]
async fn save_settings(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    settings: Settings,
) -> Result<Settings, String> {
    let m = state.monitor()?;
    let app_for_sync = app.clone();
    let cfg: Config = match tauri::async_runtime::spawn_blocking(move || -> Result<Config, String> {
        let cfg: Config = settings::save(&settings)?;
        rmon_core::config::set_global(cfg.clone());
        sync_autostart(&app_for_sync, cfg.app.autostart)?;
        Ok(cfg)
    })
    .await
    {
        Ok(Ok(cfg)) => cfg,
        Ok(Err(e)) => {
            eprintln!("rmon: настройки не сохранены: {e}");
            return Err(e);
        }
        Err(e) => {
            eprintln!("rmon: настройки: {e}");
            return Err(e.to_string());
        }
    };
    m.set_thresholds(cfg.thresholds.clone());
    if let Some(g) = m.guard() {
        g.reload();
    }
    if let Some(d) = m.dashboard() {
        // Сбросить кэш значка, чтобы заголовок появился/исчез сразу.
        state.tray.lock().unwrap_or_else(|e| e.into_inner()).title = Some(String::from("\u{0}"));
        update_tray(&app, &state, Some(&d));
    }
    get_settings(app).await
}

/// Открыть `config.toml` в редакторе по умолчанию (списки правил редактируются там).
#[tauri::command]
fn open_config() -> Result<(), String> {
    let path = rmon_core::config::config_file();
    if !path.exists()
        && let Err(e) = settings::write_validated(&path, "# Настройки Resource Monitor (rmon). Справка: docs/SPEC.md\n")
    {
        eprintln!("rmon: конфиг не создан: {e}");
        return Err(e);
    }
    if let Err(e) = open_path(&path) {
        eprintln!("rmon: конфиг не открыт: {e}");
        return Err(e);
    }
    Ok(())
}

fn open_path(path: &std::path::Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let mut cmd = std::process::Command::new("/usr/bin/open");
    #[cfg(target_os = "macos")]
    cmd.arg("-t");
    #[cfg(windows)]
    let mut cmd = std::process::Command::new("notepad");
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = std::process::Command::new("xdg-open");
    cmd.arg(path).spawn().map(|_| ()).map_err(|e| format!("{}: {e}", path.display()))
}

/// Точка входа приложения.
pub fn run() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_autostart::init(MacosLauncher::LaunchAgent, Some(vec![AUTOSTART_ARG])))
        .plugin(tauri_plugin_notification::init())
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![
            subscribe,
            process_details,
            kill_process,
            kill_processes,
            read_journal,
            read_history,
            app_icon,
            guard_status,
            get_settings,
            save_settings,
            open_config,
        ])
        .setup(|app| {
            eprintln!("rmon: старт Resource Monitor {}", app.package_info().version);
            let handle = app.handle().clone();
            TrayIconBuilder::with_id("main")
                .icon(tray_template())
                .icon_as_template(true)
                .tooltip("Resource Monitor")
                .menu(&build_menu(&handle, &TrayView::default())?)
                .on_menu_event(|app, ev| match ev.id().as_ref() {
                    "quit" => app.exit(0),
                    "settings" => show_main(app, Some("settings")),
                    "guard_note" => show_main(app, Some("guard")),
                    "guard" => {
                        let on = app.state::<AppState>().tray.lock().map(|t| t.guard_on).unwrap_or(false);
                        toggle_guard(app, Some(!on), None);
                    }
                    "guard_dry" => {
                        let dry = app.state::<AppState>().tray.lock().map(|t| t.guard_dry).unwrap_or(false);
                        toggle_guard(app, None, Some(!dry));
                    }
                    id if id.starts_with('s') => show_main(app, Some("suspects")),
                    _ => show_main(app, None),
                })
                .build(app)?;

            // Автозапуск при входе — как сказано в config.toml (по умолчанию включён).
            let want = rmon_core::config::global().app.autostart;
            if let Err(e) = sync_autostart(&handle, want) {
                eprintln!("rmon: {e}");
            }
            // Запуск при входе — тихий: только значок, окно по клику.
            if std::env::args().any(|a| a == AUTOSTART_ARG)
                && let Some(w) = app.get_webview_window("main")
            {
                let _ = w.hide();
            }

            let notify = handle.clone();
            let guard_app = handle.clone();
            let monitor = monitor::spawn_guarded(
                MonitorConfig { timeline: true, ..MonitorConfig::default() },
                move |d| deliver(&notify, d),
                move |ev| on_guard_event(&guard_app, ev),
            )?;
            *app.state::<AppState>().monitor.lock().unwrap_or_else(|e| e.into_inner()) = Some(monitor);
            Ok(())
        })
        .on_window_event(|window, event| {
            // Закрытие окна — прячем: значок в строке меню и сторож продолжают работать.
            if let WindowEvent::CloseRequested { api, .. } = event {
                let _ = window.hide();
                api.prevent_close();
            }
        })
        .build(tauri::generate_context!())
        .expect("не удалось запустить Resource Monitor");

    app.run(|app, event| {
        #[cfg(target_os = "macos")]
        if let tauri::RunEvent::Reopen { .. } = event {
            show_main(app, None);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (app, event);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(img: &Image<'_>, x: u32, y: u32) -> (u8, u8, u8, u8) {
        let i = ((y * img.width() + x) * 4) as usize;
        let d = img.rgba();
        (d[i], d[i + 1], d[i + 2], d[i + 3])
    }

    #[test]
    fn tray_template_is_monochrome_with_transparent_corners() {
        let img = tray_template();
        assert_eq!((img.width(), img.height()), (44, 44));
        for (x, y) in [(0, 0), (43, 0), (0, 43), (43, 43)] {
            assert_eq!(pixel(&img, x, y).3, 0, "угол ({x},{y}) должен быть прозрачным");
        }
        let arc = pixel(&img, 6, 30);
        assert_eq!((arc.0, arc.1, arc.2), (0, 0, 0));
        assert!(arc.3 > 0, "дуга должна быть нарисована");
        let needle = pixel(&img, 37, 11);
        assert_eq!((needle.0, needle.1, needle.2), (0, 0, 0));
        assert!(needle.3 > 0, "стрелка должна быть нарисована");
    }

    #[test]
    fn tray_pressure_colors_arc_by_pressure_with_white_needle() {
        let img = tray_pressure(Pressure::Critical);
        let arc = pixel(&img, 6, 30);
        assert_eq!((arc.0, arc.1, arc.2), ICON_RED);
        let needle = pixel(&img, 37, 11);
        assert_eq!((needle.0, needle.1, needle.2), ICON_WHITE);
        assert!(needle.3 > 0);
    }
}
