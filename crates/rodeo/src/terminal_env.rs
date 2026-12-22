use std::collections::BTreeMap;
use std::path::Path;

use config::{Config, ShellMode};

const CLEAR_PREFIXES: &[&str] = &[
    "ITERM_",
    "LC_TERMINAL",
    "WEZTERM_",
    "KITTY_",
    "WT_",
    "TMUX",
    "ZELLIJ",
    "CLAUDE_CODE_",
    "CODEX_",
    "OMP_",
];
const CLEAR_EXACT: &[&str] = &["STY", "CLAUDECODE", "TERM_PROGRAM", "TERM_PROGRAM_VERSION"];

pub struct PaneEnvParams<'a> {
    pub workspace_id: &'a str,
    pub tab_id: &'a str,
    pub pane_id: &'a str,
    pub ctl_socket: Option<&'a Path>,
    pub bin_path: Option<&'a Path>,
    pub user_env: &'a [(String, String)],
    pub inherited_keys: &'a [String],
}

pub fn shell_argv(config: &Config) -> Vec<String> {
    let shell = config.terminal.default_shell.trim();
    if shell.is_empty() {
        return Vec::new();
    }
    let login = match config.terminal.shell_mode {
        ShellMode::Login => true,
        ShellMode::NonLogin => false,
        ShellMode::Auto => cfg!(target_os = "macos"),
    };
    let mut argv = vec![shell.to_owned()];
    if login {
        argv.push("-l".to_owned());
    }
    argv
}

pub fn expand(path: &str, home: &str) -> String {
    let path = path.trim();
    if path == "~" {
        return home.to_owned();
    }
    match path.strip_prefix("~/") {
        Some(rest) => format!("{}/{rest}", home.trim_end_matches('/')),
        None => path.to_owned(),
    }
}

pub fn validate_env_pair(raw: &str) -> Result<(String, String), String> {
    let Some((key, value)) = raw.split_once('=') else {
        return Err(format!("invalid --env '{raw}': expected KEY=VALUE"));
    };
    if key.is_empty() {
        return Err(format!("invalid --env '{raw}': key cannot be empty"));
    }
    if key.contains('\0') || value.contains('\0') {
        return Err(format!("invalid --env '{raw}': contains NUL byte"));
    }
    Ok((key.to_owned(), value.to_owned()))
}

pub fn should_clear(key: &str) -> bool {
    CLEAR_EXACT.contains(&key) || CLEAR_PREFIXES.iter().any(|p| key.starts_with(p))
}

pub fn build_env(params: &PaneEnvParams<'_>) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    // 1. Blank out outer terminal / agent session variables that may be inherited.
    for key in params.inherited_keys {
        if should_clear(key) {
            env.insert(key.clone(), String::new());
        }
    }
    // 2. Default terminal identity variables.
    env.insert("TERM_PROGRAM".to_owned(), "herdr".to_owned());
    env.insert(
        "TERM_PROGRAM_VERSION".to_owned(),
        env!("CARGO_PKG_VERSION").to_owned(),
    );
    if let Some(bin) = params.bin_path {
        env.insert("HERDR_BIN_PATH".to_owned(), bin.display().to_string());
    }
    env.insert("fish_handle_reflow".to_owned(), "0".to_owned());
    // 3. Caller-provided --env KEY=VALUE pairs.
    for (k, v) in params.user_env {
        env.insert(k.clone(), v.clone());
    }
    // 4. Authoritative managed variables (never overridable by --env).
    env.insert("HERDR_ENV".to_owned(), "1".to_owned());
    env.insert(
        "HERDR_WORKSPACE_ID".to_owned(),
        params.workspace_id.to_owned(),
    );
    env.insert("HERDR_TAB_ID".to_owned(), params.tab_id.to_owned());
    env.insert("HERDR_PANE_ID".to_owned(), params.pane_id.to_owned());
    if let Some(socket) = params.ctl_socket {
        env.insert(
            config::CTL_SOCKET_ENV.to_owned(),
            socket.display().to_string(),
        );
    }
    env
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_env_clears_outer_vars_applies_user_env_and_locks_authoritative_vars() {
        let inherited = vec![
            "ITERM_SESSION_ID".into(),
            "TMUX".into(),
            "KITTY_WINDOW_ID".into(),
            "CLAUDECODE".into(),
            "CODEX_THREAD".into(),
            "HOME".into(),
        ];
        let user = vec![
            ("FOO".into(), "bar".into()),
            ("TERM_PROGRAM".into(), "custom".into()),
            ("HERDR_PANE_ID".into(), "spoof".into()),
            ("RODEO_CTL_SOCKET".into(), "/bad".into()),
        ];
        let sock = Path::new("/tmp/rodeo/1.sock");
        let bin = Path::new("/usr/local/bin/rodeo");
        let env = build_env(&PaneEnvParams {
            workspace_id: "sp1",
            tab_id: "tb1",
            pane_id: "p1",
            ctl_socket: Some(sock),
            bin_path: Some(bin),
            user_env: &user,
            inherited_keys: &inherited,
        });
        assert_eq!(env.get("ITERM_SESSION_ID").map(String::as_str), Some(""));
        assert_eq!(env.get("TMUX").map(String::as_str), Some(""));
        assert_eq!(env.get("KITTY_WINDOW_ID").map(String::as_str), Some(""));
        assert_eq!(env.get("CLAUDECODE").map(String::as_str), Some(""));
        assert_eq!(env.get("CODEX_THREAD").map(String::as_str), Some(""));
        assert!(!env.contains_key("HOME"));
        assert_eq!(env.get("FOO").map(String::as_str), Some("bar"));
        assert_eq!(env.get("TERM_PROGRAM").map(String::as_str), Some("custom"));
        assert_eq!(
            env.get("HERDR_BIN_PATH").map(String::as_str),
            Some("/usr/local/bin/rodeo")
        );
        assert_eq!(env.get("fish_handle_reflow").map(String::as_str), Some("0"));
        assert_eq!(env.get("HERDR_ENV").map(String::as_str), Some("1"));
        assert_eq!(
            env.get("HERDR_WORKSPACE_ID").map(String::as_str),
            Some("sp1")
        );
        assert_eq!(env.get("HERDR_TAB_ID").map(String::as_str), Some("tb1"));
        assert_eq!(env.get("HERDR_PANE_ID").map(String::as_str), Some("p1"));
        assert_eq!(
            env.get(config::CTL_SOCKET_ENV).map(String::as_str),
            Some("/tmp/rodeo/1.sock")
        );
    }

    #[test]
    fn validate_env_pair_rejects_bad_inputs() {
        assert_eq!(validate_env_pair("A=b=c"), Ok(("A".into(), "b=c".into())));
        assert!(validate_env_pair("NOEQUALS").is_err());
        assert!(validate_env_pair("=val").is_err());
        assert!(validate_env_pair("A=b\0c").is_err());
    }

    #[test]
    fn build_env_allows_user_override_for_herdr_bin_path_and_omits_when_none() {
        let env = build_env(&PaneEnvParams {
            workspace_id: "sp1",
            tab_id: "tb1",
            pane_id: "p1",
            ctl_socket: None,
            bin_path: None,
            user_env: &[],
            inherited_keys: &[],
        });
        assert!(!env.contains_key("HERDR_BIN_PATH"));

        let env = build_env(&PaneEnvParams {
            workspace_id: "sp1",
            tab_id: "tb1",
            pane_id: "p1",
            ctl_socket: None,
            bin_path: Some(Path::new("/default/rodeo")),
            user_env: &[("HERDR_BIN_PATH".into(), "/custom/rodeo".into())],
            inherited_keys: &[],
        });
        assert_eq!(
            env.get("HERDR_BIN_PATH").map(String::as_str),
            Some("/custom/rodeo")
        );
    }
}
