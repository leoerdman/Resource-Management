//! Сборщик снимков: платформа → [`Snapshot`], CPU по разнице двух снимков.

use std::collections::HashMap;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::error::Result;
use crate::model::{HostStats, ProcessInfo, Snapshot, SystemMemory};
use crate::platform::{self, Platform};

/// Делает снимки. Держит прошлое процессорное время, чтобы считать `cpu_pct`.
pub struct Collector {
    platform: Box<dyn Platform>,
    /// (pid, started_at) → (cpu_time_ns, когда).
    last: HashMap<(i32, u64), u64>,
    last_at: Option<Instant>,
    /// Последняя удавшаяся память системы — для частичного снимка при отказе платформы.
    last_system: Option<SystemMemory>,
    /// Последний снимок неполный: платформа отказала в части данных.
    degraded: bool,
}

impl Collector {
    /// Сборщик для текущей ОС.
    pub fn new() -> Result<Self> {
        Ok(Self::with_platform(platform::current()?))
    }

    /// Сборщик поверх своей платформы (тесты, другие ОС).
    pub fn with_platform(platform: Box<dyn Platform>) -> Self {
        Self { platform, last: HashMap::new(), last_at: None, last_system: None, degraded: false }
    }

    /// Неполон ли последний снимок (платформа отказала в части данных).
    pub fn degraded(&self) -> bool {
        self.degraded
    }

    /// Снимок системы и всех процессов. Устойчив к отказу платформы: вместо ошибки
    /// отдаёт частичный снимок (последняя удавшаяся память, пустой список процессов)
    /// и помечает его [`Collector::degraded`] — монитор не должен останавливаться,
    /// когда система на пределе.
    pub fn snapshot(&mut self) -> Result<Snapshot> {
        let mut degraded = false;
        let system = match self.platform.system_memory() {
            Ok(s) => {
                self.last_system = Some(s);
                s
            }
            Err(_) => {
                degraded = true;
                self.last_system.unwrap_or_default()
            }
        };
        let samples = match self.platform.processes() {
            Ok(s) => s,
            Err(_) => {
                degraded = true;
                Vec::new()
            }
        };
        self.degraded = degraded;
        let now = Instant::now();
        let elapsed_ns = self.last_at.map(|t| now.duration_since(t).as_nanos() as f64);

        let mut next = HashMap::with_capacity(samples.len());
        let mut processes: Vec<ProcessInfo> = samples
            .into_iter()
            .map(|s| {
                let key = (s.info.pid, s.info.started_at);
                let mut info = s.info;
                if let (Some(el), Some(prev)) = (elapsed_ns, self.last.get(&key))
                    && el > 0.0
                {
                    info.cpu_pct = (s.cpu_time_ns.saturating_sub(*prev) as f64 * 100.0 / el) as f32;
                }
                next.insert(key, s.cpu_time_ns);
                info
            })
            .collect();
        // Хелперы браузера наследуют группу headless-родителя (по цепочке ppid).
        crate::group::mark_headless_browsers(&mut processes);
        self.last = next;
        self.last_at = Some(now);
        Ok(Snapshot { taken_at: unix_now(), system, processes })
    }

    /// Свежий вид одного процесса — для сверки личности перед снятием.
    pub fn process(&mut self, pid: i32) -> Result<Option<ProcessInfo>> {
        self.platform.process(pid)
    }

    /// Рабочий каталог процесса.
    pub fn cwd(&mut self, pid: i32) -> Result<Option<String>> {
        self.platform.cwd(pid)
    }

    /// Нагрузка, диск и время с загрузки — для ленты истории.
    pub fn host_stats(&self) -> HostStats {
        self.platform.host_stats()
    }

    /// Доступ к платформе (снятие процессов).
    pub fn platform_mut(&mut self) -> &mut dyn Platform {
        self.platform.as_mut()
    }
}

/// Текущее время, unix-секунды.
pub fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Error;
    use crate::model::GIB;
    use crate::platform::{ProcessSample, Signal};

    struct Flaky {
        fail_system: bool,
        fail_processes: bool,
    }

    impl Platform for Flaky {
        fn system_memory(&self) -> Result<SystemMemory> {
            if self.fail_system {
                Err(Error::Invalid { what: "host_statistics64", detail: "kern_return".into() })
            } else {
                Ok(SystemMemory { total: 24 * GIB, ..SystemMemory::default() })
            }
        }

        fn processes(&mut self) -> Result<Vec<ProcessSample>> {
            if self.fail_processes {
                Err(Error::Invalid { what: "proc_listallpids", detail: "нет памяти".into() })
            } else {
                Ok(Vec::new())
            }
        }

        fn process(&mut self, _pid: i32) -> Result<Option<ProcessInfo>> {
            Ok(None)
        }

        fn signal(&mut self, _pid: i32, _signal: Signal) -> Result<()> {
            Ok(())
        }

        fn alive(&mut self, _pid: i32) -> Result<bool> {
            Ok(false)
        }
    }

    #[test]
    fn degraded_snapshot_instead_of_error() {
        // Отказ списка процессов: частичный снимок с пометкой, а не ошибка.
        let mut c = Collector::with_platform(Box::new(Flaky { fail_system: false, fail_processes: true }));
        let s = c.snapshot().unwrap();
        assert!(c.degraded(), "частичный снимок помечен");
        assert!(s.processes.is_empty(), "нет списка процессов — пусто, не ошибка");
        assert!(s.system.total > 0, "память системы прочитана");

        // Отказ памяти системы: нули с пометкой, а не ошибка.
        let mut c = Collector::with_platform(Box::new(Flaky { fail_system: true, fail_processes: false }));
        let s = c.snapshot().unwrap();
        assert!(c.degraded());
        assert_eq!(s.system.total, 0, "нет последней удавшейся памяти — нули, не ошибка");

        // Всё в порядке — не помечен.
        let mut c = Collector::with_platform(Box::new(Flaky { fail_system: false, fail_processes: false }));
        let s = c.snapshot().unwrap();
        assert!(!c.degraded(), "полный снимок не помечен");
        assert!(s.system.total > 0);
    }
}
