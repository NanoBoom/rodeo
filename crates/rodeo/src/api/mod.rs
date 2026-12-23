pub mod attach;
pub mod backend;
pub mod ctl;
pub mod handlers;
pub mod hc_ops;
pub mod keys;
pub mod metadata;
pub mod schema;

use std::collections::HashMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub mod err {
    pub const WORKSPACE_NOT_FOUND: &str = "workspace_not_found";
    pub const WORKSPACE_GROUP_CLOSE_REQUIRED: &str = "workspace_group_close_required";
    pub const TAB_NOT_FOUND: &str = "tab_not_found";
    pub const CONFIRMATION_REQUIRED: &str = "confirmation_required";
    pub const PANE_NOT_FOUND: &str = "pane_not_found";
    pub const INVALID_TARGET: &str = "invalid_target";
    pub const INVALID_ARGUMENT: &str = "invalid_argument";
    pub const INVALID_KEY: &str = "invalid_key";
    pub const NOT_CLOSABLE: &str = "not_closable";
    pub const CROSS_MACHINE_MOVE_UNSUPPORTED: &str = "cross_machine_move_unsupported";
    pub const DOC_CONFLICT: &str = "doc_conflict";
    pub const MACHINE_UNAVAILABLE: &str = "machine_unavailable";
    pub const NOT_GIT_WORKTREE: &str = "not_git_worktree";
    pub const LINKED_WORKTREE_SOURCE: &str = "linked_worktree_source";
    pub const NOT_LINKED_WORKTREE: &str = "not_linked_worktree";
    pub const WORKTREE_NOT_FOUND: &str = "worktree_not_found";
    pub const WORKTREE_DIRTY: &str = "worktree_dirty";
    pub const METADATA_SEQUENCE_SOURCE_LIMIT: &str = "metadata_sequence_source_limit";
    pub const AGENT_NOT_FOUND: &str = "agent_not_found";
    pub const AGENT_NOT_READY: &str = "agent_not_ready";
    pub const AGENT_BLOCKED: &str = "agent_blocked";
    pub const AGENT_PANE_BUSY: &str = "agent_pane_busy";
    pub const AGENT_PROMPT_STALLED: &str = "agent_prompt_stalled";
    pub const AGENT_START_FAILED: &str = "agent_start_failed";
    pub const TIMEOUT: &str = "timeout";
    pub const UNSUPPORTED_OPERATION: &str = "unsupported_operation";
    pub const HC_ERROR: &str = "hc_error";
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiGroup {
    Workspace,
    Worktree,
    Tab,
    Pane,
    Agent,
    Terminal,
    Notification,
    Status,
    Api,
    Completion,
    Server,
    Machine,
}

impl ApiGroup {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Workspace => "workspace",
            Self::Worktree => "worktree",
            Self::Tab => "tab",
            Self::Pane => "pane",
            Self::Agent => "agent",
            Self::Terminal => "terminal",
            Self::Notification => "notification",
            Self::Status => "status",
            Self::Api => "api",
            Self::Completion => "completion",
            Self::Server => "server",
            Self::Machine => "machine",
        }
    }
}

#[derive(Debug, Clone)]
pub struct CliContext {
    pub session: String,
    pub machine: Option<String>,
    pub env: hc::Env,
    pub paths: config::Paths,
    pub config: config::Config,
}

pub fn resolve_session(explicit: Option<&str>, lookup: impl Fn(&str) -> Option<String>) -> String {
    let pick = |raw: Option<String>| raw.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    pick(explicit.map(str::to_owned))
        .or_else(|| pick(lookup("HC_SESSION")))
        .or_else(|| pick(lookup("HERDR_SESSION")))
        .unwrap_or_else(|| "default".to_owned())
}

impl CliContext {
    pub fn from_env(
        paths: config::Paths,
        session: Option<String>,
        machine: Option<String>,
    ) -> Self {
        let mut env = hc::Env::current();
        let resolved_session = resolve_session(session.as_deref(), |k| std::env::var(k).ok());
        env.set("HC_SESSION", &resolved_session);
        let loaded = config::Config::load(&paths.config);
        Self {
            session: resolved_session,
            machine,
            env,
            paths,
            config: loaded.config,
        }
    }

    pub fn prefs_path(&self) -> PathBuf {
        self.paths.preferences(&self.session)
    }

    pub fn view_path(&self) -> PathBuf {
        self.prefs_path().with_extension("view.json")
    }

    pub fn env_var(&self, name: &str) -> Option<String> {
        self.env
            .get(name)
            .map(|v| v.to_string_lossy().into_owned())
            .filter(|v| !v.is_empty())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum CliOutcome {
    Json {
        id: String,
        result: Value,
    },
    RawText(String),
    Silent,
    Help(String),
    ApiError {
        id: String,
        code: String,
        message: String,
    },
    Failure {
        stdout: Option<String>,
        stderr: Option<String>,
    },
    UsageError(String),
}

impl CliOutcome {
    pub fn ok_json(id: impl Into<String>, result: Value) -> Self {
        Self::Json {
            id: id.into(),
            result,
        }
    }

    pub fn api_err(
        id: impl Into<String>,
        code: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self::ApiError {
            id: id.into(),
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Json { .. } | Self::RawText(_) | Self::Silent | Self::Help(_) => 0,
            Self::ApiError { .. } | Self::Failure { .. } => 1,
            Self::UsageError(_) => 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArgItem<'a> {
    Help,
    Flag {
        name: &'a str,
        inline: Option<&'a str>,
    },
    Positional(&'a str),
    Separator,
}

#[derive(Debug, Clone)]
pub struct ArgCursor<'a> {
    args: &'a [String],
    pos: usize,
    after_sep: bool,
}

impl<'a> ArgCursor<'a> {
    pub fn new(args: &'a [String]) -> Self {
        Self {
            args,
            pos: 0,
            after_sep: false,
        }
    }

    pub fn next_item(&mut self) -> Option<ArgItem<'a>> {
        let raw = self.args.get(self.pos)?.as_str();
        self.pos += 1;
        if self.after_sep {
            return Some(ArgItem::Positional(raw));
        }
        if raw == "--" {
            self.after_sep = true;
            return Some(ArgItem::Separator);
        }
        if matches!(raw, "-h" | "--help") {
            return Some(ArgItem::Help);
        }
        if raw.starts_with("--") {
            if let Some((name, val)) = raw.split_once('=') {
                return Some(ArgItem::Flag {
                    name,
                    inline: Some(val),
                });
            }
            return Some(ArgItem::Flag {
                name: raw,
                inline: None,
            });
        }
        Some(ArgItem::Positional(raw))
    }

    pub fn take_value(
        &mut self,
        flag: &str,
        inline: Option<&'a str>,
    ) -> Result<&'a str, CliOutcome> {
        if let Some(val) = inline {
            return Ok(val);
        }
        let Some(next) = self.args.get(self.pos) else {
            return Err(CliOutcome::UsageError(format!("{flag} requires a value")));
        };
        self.pos += 1;
        Ok(next.as_str())
    }

    pub fn expect_no_value(flag: &str, inline: Option<&'a str>) -> Result<(), CliOutcome> {
        if inline.is_some() {
            return Err(CliOutcome::UsageError(format!(
                "{flag} does not take a value"
            )));
        }
        Ok(())
    }

    pub fn rest(&mut self) -> &'a [String] {
        let slice = &self.args[self.pos..];
        self.pos = self.args.len();
        slice
    }
}

/// Expand `--flag=value` into `["--flag", "value"]`, stopping at `"--"`.
#[cfg(test)]
pub fn expand_equals_args(args: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len());
    let mut after_sep = false;
    for arg in args {
        if after_sep {
            out.push(arg.clone());
            continue;
        }
        if arg == "--" {
            after_sep = true;
            out.push(arg.clone());
            continue;
        }
        if arg.starts_with("--")
            && let Some((flag, value)) = arg.split_once('=')
        {
            out.push(flag.to_owned());
            out.push(value.to_owned());
            continue;
        }
        out.push(arg.clone());
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CtlReadSource {
    Visible,
    Recent,
    RecentUnwrapped,
    Detection,
}

impl CtlReadSource {
    pub const fn to_vt(self) -> vt::ReadSource {
        match self {
            Self::Visible => vt::ReadSource::Visible,
            Self::Recent => vt::ReadSource::Recent,
            Self::RecentUnwrapped => vt::ReadSource::RecentUnwrapped,
            Self::Detection => vt::ReadSource::Detection,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CtlReadFormat {
    Text,
    Ansi,
}

impl CtlReadFormat {
    pub const fn to_vt(self) -> vt::ReadFormat {
        match self {
            Self::Text => vt::ReadFormat::Text,
            Self::Ansi => vt::ReadFormat::Ansi,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CtlReadSnapshot {
    pub text: String,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ViewSnapshot {
    pub space: Option<String>,
    pub tabs: HashMap<String, String>,
    pub focus: HashMap<String, String>,
    pub zoomed: Vec<String>,
    pub area_x: u16,
    pub area_y: u16,
    pub area_width: u16,
    pub area_height: u16,
    pub cell_width: u32,
    pub cell_height: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ViewMutation {
    FocusSpace {
        space_id: String,
    },
    FocusTab {
        #[serde(default)]
        space_id: String,
        tab_id: String,
    },
    FocusPane {
        #[serde(default)]
        space_id: String,
        #[serde(default)]
        tab_id: String,
        pane_id: String,
    },
    SetZoom {
        tab_id: String,
        zoomed: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PaneInput {
    RawText { text: String },
    Keys { keys: Vec<String> },
    Paste { text: String, submit_enter: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CtlToastPosition {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl CtlToastPosition {
    pub const fn to_config(self) -> config::ToastPosition {
        match self {
            Self::TopLeft => config::ToastPosition::TopLeft,
            Self::TopRight => config::ToastPosition::TopRight,
            Self::BottomLeft => config::ToastPosition::BottomLeft,
            Self::BottomRight => config::ToastPosition::BottomRight,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum CtlNotificationSound {
    #[default]
    None,
    Done,
    Request,
}

impl CtlNotificationSound {
    pub const fn to_config(self) -> Option<config::Sound> {
        match self {
            Self::None => None,
            Self::Done => Some(config::Sound::Done),
            Self::Request => Some(config::Sound::Request),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum CtlRequest {
    GetView,
    ApplyView {
        mutation: ViewMutation,
    },
    ReadPane {
        pane_id: String,
        source: CtlReadSource,
        lines: Option<usize>,
        format: CtlReadFormat,
    },
    WritePane {
        pane_id: String,
        input: PaneInput,
    },
    SetWindowTitle {
        title: Option<String>,
    },
    ShowNotification {
        title: String,
        body: Option<String>,
        position: Option<CtlToastPosition>,
        sound: CtlNotificationSound,
    },
    ReloadConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CtlResponse {
    View {
        view: ViewSnapshot,
    },
    Ok,
    Read {
        snapshot: Option<CtlReadSnapshot>,
    },
    Written {
        written: bool,
    },
    WindowTitle {
        changed: bool,
        reason: String,
    },
    Notification {
        shown: bool,
        reason: String,
    },
    ReloadConfig {
        status: String,
        diagnostics: Vec<String>,
    },
    Error {
        code: String,
        message: String,
    },
}

pub async fn run_cli(ctx: CliContext, group: ApiGroup, args: Vec<String>) -> CliOutcome {
    handlers::dispatch(&ctx, group, &args).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expand_equals_stops_after_double_dash() {
        let input: Vec<String> = [
            "--workspace=sp1",
            "--label=hello=world",
            "--",
            "--flag=kept",
            "-x",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        assert_eq!(
            expand_equals_args(&input),
            vec![
                "--workspace",
                "sp1",
                "--label",
                "hello=world",
                "--",
                "--flag=kept",
                "-x",
            ]
        );
    }

    #[test]
    fn resolve_session_skips_blank_candidates() {
        assert_eq!(
            resolve_session(None, |k| match k {
                "HC_SESSION" => Some("   ".into()),
                "HERDR_SESSION" => Some("work".into()),
                _ => None,
            }),
            "work"
        );
        assert_eq!(
            resolve_session(Some("cli"), |k| (k == "HC_SESSION").then(|| "env".into())),
            "cli"
        );
        assert_eq!(resolve_session(Some(""), |_| None), "default");
    }

    #[test]
    fn arg_cursor_handles_inline_values_help_as_value_and_separator() {
        let args: Vec<String> = ["--match", "--help", "--label=a=b", "--", "--help", "--x=y"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let mut c = ArgCursor::new(&args);
        assert_eq!(
            c.next_item(),
            Some(ArgItem::Flag {
                name: "--match",
                inline: None
            })
        );
        assert_eq!(c.take_value("--match", None).unwrap(), "--help");
        assert_eq!(
            c.next_item(),
            Some(ArgItem::Flag {
                name: "--label",
                inline: Some("a=b")
            })
        );
        assert_eq!(c.take_value("--label", Some("a=b")).unwrap(), "a=b");
        assert_eq!(c.next_item(), Some(ArgItem::Separator));
        assert_eq!(c.next_item(), Some(ArgItem::Positional("--help")));
        assert_eq!(c.next_item(), Some(ArgItem::Positional("--x=y")));
        assert_eq!(c.next_item(), None);

        let missing: Vec<String> = vec!["--source".into()];
        let mut c2 = ArgCursor::new(&missing);
        assert!(matches!(c2.next_item(), Some(ArgItem::Flag { .. })));
        assert_eq!(c2.take_value("--source", None).unwrap_err().exit_code(), 2);
        assert_eq!(
            ArgCursor::expect_no_value("--focus", Some("true"))
                .unwrap_err()
                .exit_code(),
            2
        );
    }

    #[test]
    fn outcomes_map_to_expected_exit_codes() {
        assert_eq!(CliOutcome::Silent.exit_code(), 0);
        assert_eq!(
            CliOutcome::ok_json("cli:tab:list", serde_json::json!({})).exit_code(),
            0
        );
        assert_eq!(CliOutcome::RawText("ok".into()).exit_code(), 0);
        assert_eq!(CliOutcome::Help("usage".into()).exit_code(), 0);
        assert_eq!(
            CliOutcome::api_err("cli:tab:get", err::TAB_NOT_FOUND, "missing").exit_code(),
            1
        );
        assert_eq!(CliOutcome::UsageError("bad flag".into()).exit_code(), 2);
    }
}
