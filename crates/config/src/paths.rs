use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

pub const CONFIG_PATH_ENV: &str = "RODEO_CONFIG_PATH";
pub const HERDR_CONFIG_PATH_ENV: &str = "HERDR_CONFIG_PATH";
pub const CTL_SOCKET_ENV: &str = "RODEO_CTL_SOCKET";
pub const APP_DIR: &str = "rodeo";
const CONFIG_FILE: &str = "config.toml";
/// Conservative ceiling for `sun_path` so sockets never hit macOS's 103-byte limit.
const MAX_CTL_SOCKET_BYTES: usize = 96;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    pub config: PathBuf,
    pub state: PathBuf,
    pub herdr_config: PathBuf,
    runtime_dir: Option<PathBuf>,
    user_tag: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Migration {
    pub from: PathBuf,
    pub to: PathBuf,
}

impl Paths {
    pub fn from_env() -> Self {
        Self::from_lookup(|name| std::env::var_os(name))
    }

    pub fn from_lookup(lookup: impl Fn(&str) -> Option<OsString>) -> Self {
        let var = |name: &str| {
            lookup(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        let home = var("HOME");
        let config_home =
            var("XDG_CONFIG_HOME").or_else(|| home.as_ref().map(|home| home.join(".config")));
        let config_dir = |app: &str| {
            config_home
                .as_ref()
                .map_or_else(|| std::env::temp_dir().join(app), |base| base.join(app))
        };
        let state = var("XDG_STATE_HOME")
            .map(|base| base.join(APP_DIR))
            .or_else(|| {
                home.as_ref()
                    .map(|home| home.join(".local/state").join(APP_DIR))
            })
            .unwrap_or_else(|| std::env::temp_dir().join(format!("{APP_DIR}-state")));
        let runtime_dir = var("XDG_RUNTIME_DIR");
        let user_tag = var("UID")
            .or_else(|| var("USER"))
            .and_then(|p| p.into_os_string().into_string().ok())
            .map(|s| sanitize_tag(&s))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "user".to_owned());
        Self {
            config: var(CONFIG_PATH_ENV).unwrap_or_else(|| config_dir(APP_DIR).join(CONFIG_FILE)),
            state,
            herdr_config: var(HERDR_CONFIG_PATH_ENV)
                .unwrap_or_else(|| config_dir("herdr").join(CONFIG_FILE)),
            runtime_dir,
            user_tag,
        }
    }

    pub fn config_dir(&self) -> &Path {
        self.config.parent().unwrap_or_else(|| Path::new("."))
    }

    pub fn preferences(&self, session: &str) -> PathBuf {
        let name = sanitize_session(session);
        self.state.join("preferences").join(format!("{name}.json"))
    }

    pub fn ctl_dir(&self, session: &str) -> PathBuf {
        let hash = session_hash8(session);
        if let Some(runtime) = &self.runtime_dir {
            let candidate = runtime.join(APP_DIR).join("ctl").join(&hash);
            let sample = candidate.join("4294967295-999.sock");
            if sample.as_os_str().len() <= MAX_CTL_SOCKET_BYTES {
                return candidate;
            }
        }
        PathBuf::from("/tmp")
            .join(format!("{APP_DIR}-{}", self.user_tag))
            .join(hash)
    }

    pub fn ctl_socket(&self, session: &str, pid: u32, instance: u64) -> PathBuf {
        let name = if instance == 0 {
            format!("{pid}.sock")
        } else {
            format!("{pid}-{instance}.sock")
        };
        self.ctl_dir(session).join(name)
    }

    pub fn ctl_active(&self, session: &str) -> PathBuf {
        self.ctl_dir(session).join("active.json")
    }

    pub fn ctl_socket_override() -> Option<PathBuf> {
        Self::ctl_socket_override_from(|name| std::env::var_os(name))
    }

    pub fn ctl_socket_override_from(lookup: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
        lookup(CTL_SOCKET_ENV)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }

    pub fn migrate(&self) -> io::Result<Option<Migration>> {
        if self.config.exists() || !self.herdr_config.is_file() {
            return Ok(None);
        }
        if let Some(parent) = self.config.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let content = std::fs::read(&self.herdr_config)?;
        let mut file = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&self.config)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Ok(None),
            Err(error) => return Err(error),
        };
        let written = io::Write::write_all(&mut file, &content).and_then(|()| file.sync_all());
        if let Err(error) = written {
            drop(file);
            let _ = std::fs::remove_file(&self.config);
            return Err(error);
        }
        Ok(Some(Migration {
            from: self.herdr_config.clone(),
            to: self.config.clone(),
        }))
    }
}

fn sanitize_session(session: &str) -> String {
    let name: String = session
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    if name.is_empty() || name.chars().all(|ch| ch == '.') {
        "default".to_owned()
    } else {
        name
    }
}

fn sanitize_tag(raw: &str) -> String {
    raw.chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
        .take(24)
        .collect()
}

pub fn session_hash8(session: &str) -> String {
    let normalized = sanitize_session(session);
    // Deterministic FNV-1a 32-bit hash for compact cross-platform socket paths.
    let mut hash: u32 = 0x811c_9dc5;
    for byte in normalized.as_bytes() {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    format!("{hash:08x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup_from<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        move |key| {
            vars.iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| OsString::from(v))
        }
    }

    #[test]
    fn ctl_paths_stay_short_even_with_long_session_and_runtime_dir() {
        let long_runtime = format!("/var/folders/{}/T/runtime", "a".repeat(90));
        let paths = Paths::from_lookup(lookup_from(&[
            ("HOME", "/Users/dev"),
            ("XDG_RUNTIME_DIR", &long_runtime),
            ("UID", "501"),
        ]));
        let long_session = "s".repeat(200);
        let sock0 = paths.ctl_socket(&long_session, 12_345, 0);
        let sock1 = paths.ctl_socket(&long_session, 12_345, 1);
        assert!(
            sock0.as_os_str().len() < 100,
            "too long: {}",
            sock0.display()
        );
        assert!(
            sock1.as_os_str().len() < 100,
            "too long: {}",
            sock1.display()
        );
        assert_ne!(sock0, sock1);
        assert!(sock0.starts_with("/tmp/rodeo-501/"));
        assert_eq!(
            paths.ctl_active(&long_session).file_name().unwrap(),
            "active.json"
        );
    }

    #[test]
    fn ctl_dir_prefers_short_xdg_runtime_dir() {
        let paths = Paths::from_lookup(lookup_from(&[
            ("HOME", "/Users/dev"),
            ("XDG_RUNTIME_DIR", "/tmp/r"),
            ("UID", "501"),
        ]));
        let dir = paths.ctl_dir("work");
        assert_eq!(
            dir,
            PathBuf::from("/tmp/r/rodeo/ctl").join(session_hash8("work"))
        );
        assert_eq!(session_hash8("work"), session_hash8("work"));
        assert_ne!(session_hash8("work"), session_hash8("other"));
    }

    #[test]
    fn ctl_socket_override_reads_non_empty_env() {
        assert_eq!(Paths::ctl_socket_override_from(lookup_from(&[])), None);
        assert_eq!(
            Paths::ctl_socket_override_from(lookup_from(&[(CTL_SOCKET_ENV, "")])),
            None
        );
        assert_eq!(
            Paths::ctl_socket_override_from(lookup_from(&[(CTL_SOCKET_ENV, "/tmp/custom.sock")])),
            Some(PathBuf::from("/tmp/custom.sock"))
        );
    }
}
