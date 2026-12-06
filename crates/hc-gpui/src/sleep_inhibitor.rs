//! Ингибитор сна: `caffeinate -di` как дочерний процесс с гарантированной уборкой.
//!
//! Вынесен из UI, чтобы проверялся тестами без окна и без кликов: именно так
//! ловится ошибка «процесс остался висеть после закрытия приложения».

use std::process::{Child, Command};

const CAFFEINATE: &str = "/usr/bin/caffeinate";

/// Держит дочерний `caffeinate`, пока он нужен.
pub struct SleepInhibitor {
    child: Option<Child>,
    note: String,
}

impl Default for SleepInhibitor {
    fn default() -> Self {
        Self::new()
    }
}

impl SleepInhibitor {
    pub fn new() -> Self {
        Self { child: None, note: "сон разрешён".into() }
    }

    pub fn is_active(&self) -> bool {
        self.child.is_some()
    }

    pub fn note(&self) -> &str {
        &self.note
    }

    /// Переключает состояние; возвращает новое «активен».
    pub fn toggle(&mut self) -> bool {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
            self.note = "сон разрешён".into();
            return false;
        }
        match Command::new(CAFFEINATE).arg("-di").spawn() {
            Ok(child) => {
                self.note = format!("сон запрещён · pid {}", child.id());
                self.child = Some(child);
                true
            }
            Err(err) => {
                self.note = format!("caffeinate не запустился: {err}");
                false
            }
        }
    }

    /// Явная остановка (вызывается и из `Drop`).
    pub fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
            self.note = "сон разрешён".into();
        }
    }

    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().map(|c| c.id())
    }
}

impl Drop for SleepInhibitor {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Процесс жив, если его можно найти в таблице процессов.
    fn alive(pid: u32) -> bool {
        Command::new("/bin/ps")
            .args(["-p", &pid.to_string()])
            .output()
            .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).contains(&pid.to_string()))
            .unwrap_or(false)
    }

    #[test]
    fn toggle_starts_and_stops_a_real_caffeinate() {
        let mut inh = SleepInhibitor::new();
        assert!(!inh.is_active());

        assert!(inh.toggle(), "первое переключение должно включить");
        let pid = inh.pid().expect("pid должен быть известен");
        assert!(alive(pid), "caffeinate должен реально работать");

        assert!(!inh.toggle(), "второе переключение должно выключить");
        // после kill+wait его быть не должно
        assert!(!alive(pid), "caffeinate должен быть убит, а не оставлен висеть");
        assert_eq!(inh.note(), "сон разрешён");
    }

    #[test]
    fn drop_kills_the_child() {
        let pid;
        {
            let mut inh = SleepInhibitor::new();
            assert!(inh.toggle());
            pid = inh.pid().unwrap();
            assert!(alive(pid));
        } // Drop здесь
        assert!(!alive(pid), "после Drop процесс не должен остаться");
    }
}
