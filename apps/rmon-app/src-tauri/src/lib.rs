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

/// Цвета иконки: три зоны дуги-спидометра и точка давления (дизайн-токены полосы C).
const ICON_GREEN: (u8, u8, u8) = (0x2B, 0xC4, 0x6B);
const ICON_YELLOW: (u8, u8, u8) = (0xFF, 0xC4, 0x00);
const ICON_RED: (u8, u8, u8) = (0xEE, 0x44, 0x44);

fn pressure_color(p: Pressure) -> (u8, u8, u8) {
    match p {
        Pressure::Normal => ICON_GREEN,
        Pressure::Warning => ICON_YELLOW,
        Pressure::Critical => ICON_RED,
    }
}

/// Кружок давления в строке меню, 36×36 RGBA со сглаженным краем, цвет — токен давления.
fn pressure_icon(p: Pressure) -> Image<'static> {
    let (r, g, b) = pressure_color(p);
    let n = 36u32;
    let c = (n as f32 - 1.0) / 2.0;
    let rad = n as f32 * 0.36;
    let mut px = Vec::with_capacity((n * n * 4) as usize);
    for y in 0..n {
        for x in 0..n {
            let d = ((x as f32 - c).powi(2) + (y as f32 - c).powi(2)).sqrt();
            let a = (rad + 0.5 - d).clamp(0.0, 1.0);
            px.extend_from_slice(&[r, g, b, (a * 255.0) as u8]);
        }
    }
    Image::new_owned(px, n, n)
}

/// Занятая память одним числом в ГБ, без единицы — для заголовка значка.
/// Фиксированная ширина: две цифры до запятой и одна после («21,0», «09,0», «19,6»);
/// от 100 ГБ — три цифры («107,0», без обрезки). Округление — к ближайшей десятой.
fn gb_label(bytes: u64) -> String {
    let gb = bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    let tenths = (gb * 10.0).round().max(0.0) as u64;
    let whole = tenths / 10;
    let frac = tenths % 10;
    format!("{whole:02},{frac}")
}

/// Пересчитать видимое на значке. `d = None` — изменилось только состояние сторожа.
fn update_tray(app: &AppHandle, state: &AppState, d: Option<&Dashboard>) {
    let mut cur = state.tray.lock().unwrap_or_else(|e| e.into_inner());
    let mut next = cur.clone();
    let cfg = rmon_core::config::global();
    if let Some(d) = d {
        let used = fmt::bytes(d.system.used);
        next.pressure = Some(d.system.pressure);
        next.title = cfg.app.tray_title.then(|| gb_label(d.system.used));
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
        let _ = tray.set_icon(Some(pressure_icon(p)));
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

/// Подписка окна на сводку: канал заменяется новым, а последняя сводка возвращается прямо
/// в ответе команды. По каналу слать в момент подписки нельзя: окно может быть скрыто или
/// процесс страницы только что перезапущен, WebKit теряет такой вызов, а нумерация сообщений
/// канала (`Channel` в JS) после потери первого навсегда застревает — и окно висит на
/// «Загрузка…». Ответ команды доходит всегда; следующие сводки приходят по каналу.
#[tauri::command]
async fn subscribe(
    state: tauri::State<'_, AppState>,
    channel: Channel<Arc<Dashboard>>,
) -> Result<Option<Arc<Dashboard>>, String> {
    // Канал меняем до чтения сводки: тик между чтением и сохранением не потеряется.
    *state.channel.lock().unwrap_or_else(|e| e.into_inner()) = Some(channel);
    Ok(state.monitor().ok().and_then(|m| m.dashboard()))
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

/// macOS убивает процесс WebContent окна (краш, нехватка памяти, зависший GPU-процесс) — без
/// перезагрузки страницы окно остаётся пустым. Перезагружаем сами: штатный обработчик Tauri молча
/// пропускает перезагрузку, если в этот момент занят список окон.
#[cfg(target_os = "macos")]
fn on_web_content_terminated(webview: &tauri::Webview) {
    eprintln!("rmon: процесс страницы окна «{}» завершился — перезагружаю", webview.label());
    // Канал умер вместе со страницей: до новой подписки в него не шлём.
    if let Some(state) = webview.try_state::<AppState>() {
        *state.channel.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
    let webview = webview.clone();
    // Перезагрузку отправляем в очередь цикла событий, а не зовём внутри обработчика гибели
    // процесса: WebKit должен успеть поднять новый процесс страницы, иначе вызов теряется.
    std::thread::spawn(move || {
        for attempt in 1..=3u64 {
            std::thread::sleep(Duration::from_millis(attempt * 120));
            match webview.reload() {
                Ok(()) => return,
                Err(e) => eprintln!("rmon: окно не перезагрузилось (попытка {attempt}): {e}"),
            }
        }
    });
}

/// Точка входа приложения.
pub fn run() {
    let builder = tauri::Builder::default();
    #[cfg(target_os = "macos")]
    let builder = builder.on_web_content_process_terminate(on_web_content_terminated);
    let app = builder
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
                .icon(pressure_icon(Pressure::Normal))
                .tooltip("Resource Monitor")
                .menu(&build_menu(&handle, &TrayView::default())?)
                .on_menu_event(|app, ev| match ev.id().as_ref() {
                    "quit" => app.exit(0),
                    "settings" => show_main(app, Some("settings")),
                    "guard_note" => show_main(app, Some("guard")),
                    "guard" => {
                        let on = app.state::<AppState>().tray.lock().map(|t| t.guard_on).unwrap_or(false);
                        // Запись настроек и ожидание сторожа — вне главного потока: окно
                        // не должно замирать на время `guard.reload()`.
                        let app = app.clone();
                        std::thread::spawn(move || toggle_guard(&app, Some(!on), None));
                    }
                    "guard_dry" => {
                        let dry = app.state::<AppState>().tray.lock().map(|t| t.guard_dry).unwrap_or(false);
                        let app = app.clone();
                        std::thread::spawn(move || toggle_guard(&app, None, Some(!dry)));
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
    fn pressure_icon_colors_by_pressure_with_transparent_corners() {
        assert_eq!(pressure_color(Pressure::Normal), ICON_GREEN);
        assert_eq!(pressure_color(Pressure::Warning), ICON_YELLOW);
        assert_eq!(pressure_color(Pressure::Critical), ICON_RED);

        let img = pressure_icon(Pressure::Critical);
        assert_eq!((img.width(), img.height()), (36, 36));
        for (x, y) in [(0, 0), (35, 0), (0, 35), (35, 35)] {
            assert_eq!(pixel(&img, x, y).3, 0, "угол ({x},{y}) должен быть прозрачным");
        }
        let center = pixel(&img, 18, 18);
        assert_eq!((center.0, center.1, center.2), ICON_RED);
        assert!(center.3 > 0, "кружок должен быть нарисован");
    }

    #[test]
    fn gb_label_is_fixed_width() {
        assert_eq!(gb_label(0), "00,0");
        assert_eq!(gb_label(9 * 1024 * 1024 * 1024), "09,0"); // 9 ГБ — ведущий ноль
        assert_eq!(gb_label(21 * 1024 * 1024 * 1024), "21,0");
        assert_eq!(gb_label((19.96 * 1024.0 * 1024.0 * 1024.0) as u64), "20,0"); // округляется к ближайшей десятой
        assert_eq!(gb_label(21_045_339_750), "19,6"); // ~19,6 ГБ
        assert_eq!(gb_label(107 * 1024 * 1024 * 1024), "107,0"); // от 100 — три цифры, без обрезки
    }
}
