use std::io::IsTerminal;

fn env_enabled(key: &str) -> bool {
    std::env::var_os(key)
        .filter(|v| !v.is_empty() && v != "0")
        .is_some()
}

fn env_disabled(key: &str) -> bool {
    std::env::var_os(key).is_some_and(|v| v == "0")
}

fn use_color() -> bool {
    if std::env::var_os("NO_COLOR").is_some() {
        return false;
    }
    if env_disabled("CLICOLOR_FORCE") || env_disabled("FORCE_COLOR") {
        return false;
    }
    env_enabled("CLICOLOR_FORCE") || env_enabled("FORCE_COLOR") || std::io::stdout().is_terminal()
}

fn wrap(code: &str, text: &str) -> String {
    if use_color() {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_string()
    }
}

pub fn banner(text: &str) -> String {
    wrap("1;36", text)
}

pub fn step(text: &str) -> String {
    wrap("1;35", text)
}

pub fn tool(text: &str) -> String {
    wrap("36", text)
}

pub fn ok(text: &str) -> String {
    wrap("1;32", text)
}

pub fn warn(text: &str) -> String {
    wrap("33", text)
}

pub fn err(text: &str) -> String {
    wrap("1;31", text)
}

pub fn dim(text: &str) -> String {
    wrap("2", text)
}

pub fn bold(text: &str) -> String {
    wrap("1", text)
}

pub fn heading(text: &str) -> String {
    wrap("1;33", text)
}

pub fn code(text: &str) -> String {
    wrap("33", text)
}

pub fn accent(text: &str) -> String {
    wrap("1;35", text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::sync::{Mutex, MutexGuard};

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    const ENV_KEYS: [&str; 3] = ["NO_COLOR", "CLICOLOR_FORCE", "FORCE_COLOR"];

    struct EnvGuard {
        _lock: MutexGuard<'static, ()>,
        saved: Vec<(&'static str, Option<OsString>)>,
    }

    impl EnvGuard {
        fn new() -> Self {
            let lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let saved = ENV_KEYS
                .iter()
                .map(|&key| (key, std::env::var_os(key)))
                .collect();
            for &key in &ENV_KEYS {
                std::env::remove_var(key);
            }
            Self { _lock: lock, saved }
        }

        fn set(&self, key: &str, value: &str) {
            std::env::set_var(key, value);
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for &(key, ref value) in &self.saved {
                match value {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    #[test]
    fn no_color_disables_even_with_force() {
        let env = EnvGuard::new();
        env.set("NO_COLOR", "1");
        env.set("CLICOLOR_FORCE", "1");
        env.set("FORCE_COLOR", "1");

        assert!(!use_color());
        assert_eq!(wrap("1;32", "ok"), "ok");
        assert_eq!(ok("done"), "done");
    }

    #[test]
    fn clicolor_force_enables_color() {
        let env = EnvGuard::new();
        env.set("CLICOLOR_FORCE", "1");

        assert!(use_color());
        assert_eq!(wrap("1;32", "ok"), "\x1b[1;32mok\x1b[0m");
        assert_eq!(ok("done"), "\x1b[1;32mdone\x1b[0m");
    }

    #[test]
    fn force_color_enables_color() {
        let env = EnvGuard::new();
        env.set("FORCE_COLOR", "1");

        assert!(use_color());
        assert_eq!(wrap("1;32", "ok"), "\x1b[1;32mok\x1b[0m");
        assert_eq!(ok("done"), "\x1b[1;32mdone\x1b[0m");
    }

    #[test]
    fn clicolor_force_zero_disables_color() {
        let env = EnvGuard::new();
        env.set("CLICOLOR_FORCE", "0");

        assert!(!use_color());
        assert_eq!(wrap("1;32", "ok"), "ok");
        assert_eq!(ok("done"), "done");
    }

    #[test]
    fn force_color_zero_disables_color() {
        let env = EnvGuard::new();
        env.set("FORCE_COLOR", "0");

        assert!(!use_color());
        assert_eq!(wrap("1;32", "ok"), "ok");
        assert_eq!(ok("done"), "done");
    }
}
