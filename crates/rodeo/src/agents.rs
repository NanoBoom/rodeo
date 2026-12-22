use config::{Palette, StatusIndicators};
use ratatui::style::Color;

pub const SEEN: &str = "herdr.seen";

const INTERACTIVE_SHELLS: &[&str] = &[
    "sh", "bash", "zsh", "fish", "nu", "pwsh", "dash", "ksh", "tcsh", "csh",
];

pub const KNOWN_AGENTS: &[(&str, &str)] = &[
    ("pi", "pi"),
    ("claude", "claude"),
    ("codex", "codex"),
    ("gemini", "gemini"),
    ("cursor", "cursor-agent"),
    ("devin", "devin"),
    ("agy", "agy"),
    ("cline", "cline"),
    ("omp", "omp"),
    ("mastracode", "mastracode"),
    ("opencode", "opencode"),
    ("copilot", "copilot"),
    ("kimi", "kimi"),
    ("kiro", "kiro-cli"),
    ("qwen", "qwen"),
    ("maki", "maki"),
    ("droid", "droid"),
    ("amp", "amp"),
    ("grok", "grok"),
    ("hermes", "hermes"),
    ("kilo", "kilo"),
    ("qodercli", "qodercli"),
    ("letta", "letta"),
    ("muse", "muse"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceAuthority {
    Osc7501,
    Hook,
    Combined,
    Foreground,
}

impl SourceAuthority {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Osc7501 => "osc7501",
            Self::Hook => "hook",
            Self::Combined => "combined",
            Self::Foreground => "foreground",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detection {
    pub state: State,
    pub kind: String,
    pub authority: SourceAuthority,
    pub warning: Option<String>,
}

pub fn default_command(kind: &str) -> Option<&'static str> {
    let canon = canonical(kind);
    KNOWN_AGENTS
        .iter()
        .find(|(k, _)| *k == canon)
        .map(|(_, cmd)| *cmd)
}

pub fn kind_from_executable(name: &str) -> Option<&'static str> {
    let base = program_name(name).to_ascii_lowercase();
    let canon = canonical(&base);
    KNOWN_AGENTS
        .iter()
        .find(|(k, cmd)| *k == canon || *cmd == base)
        .map(|(k, _)| *k)
}

pub fn is_interactive_shell(name: &str) -> bool {
    let base = program_name(name).to_ascii_lowercase();
    INTERACTIVE_SHELLS.contains(&base.as_str())
}

fn is_non_interactive_shell_argv(argv: &[String]) -> bool {
    let args = argv.get(1..).unwrap_or(&[]);
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if matches!(arg.as_str(), "-o" | "+o" | "--rcfile" | "--init-file") {
            i += 2;
            continue;
        }
        if arg == "-c"
            || arg == "--command"
            || (arg.starts_with('-')
                && !arg.starts_with("--")
                && arg.len() > 2
                && arg[1..].contains('c'))
        {
            return true;
        }
        if arg == "--" {
            return i + 1 < args.len();
        }
        if !arg.is_empty() && !arg.starts_with('-') && !arg.starts_with('+') {
            return true;
        }
        i += 1;
    }
    false
}

pub fn is_interactive_shell_prompt(terminal: &hc::Terminal) -> bool {
    let Some(fg) = terminal.foreground.as_ref() else {
        return false;
    };
    if fg.name.is_empty() || !is_interactive_shell(&fg.name) {
        return false;
    }
    if is_non_interactive_shell_argv(&fg.argv) {
        return false;
    }
    let matches_terminal_pid = terminal
        .pid
        .is_some_and(|p| i32::try_from(p).ok() == Some(fg.pid));
    if (fg.argv.len() <= 1 || matches_terminal_pid) && is_non_interactive_shell_argv(&terminal.argv)
    {
        return false;
    }
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum State {
    Unknown,
    Idle,
    Working,
    Done,
    Blocked,
}

impl State {
    pub fn priority(self) -> u8 {
        match self {
            Self::Unknown => 0,
            Self::Idle => 1,
            Self::Working => 2,
            Self::Done => 3,
            Self::Blocked => 4,
        }
    }

    pub fn icon(self, style: StatusIndicators) -> &'static str {
        match (self, style) {
            (Self::Blocked, StatusIndicators::Symbols) => "×",
            (Self::Done, StatusIndicators::Symbols) => "✓",
            (Self::Working, StatusIndicators::Symbols) => "◐",
            (Self::Blocked | Self::Done | Self::Working, StatusIndicators::Dots) => "●",
            (Self::Idle, _) => "○",
            (Self::Unknown, _) => "·",
        }
    }

    pub fn color(self, palette: &Palette) -> Color {
        match self {
            Self::Blocked => palette.red,
            Self::Done => palette.teal,
            Self::Working => palette.yellow,
            Self::Idle => palette.green,
            Self::Unknown => palette.overlay0,
        }
    }

    pub fn text(self) -> &'static str {
        match self {
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Working => "working",
            Self::Idle => "idle",
            Self::Unknown => "unknown",
        }
    }
}

pub fn seen_turn(terminal: &hc::Terminal) -> Option<u64> {
    terminal
        .label(SEEN)
        .and_then(|seen| seen.trim().parse().ok())
}

pub fn state(terminal: &hc::Terminal, looked: Option<u64>) -> Option<State> {
    detect(terminal, looked).map(|d| d.state)
}

pub fn detect(terminal: &hc::Terminal, looked: Option<u64>) -> Option<Detection> {
    let fg_name = terminal
        .foreground
        .as_ref()
        .map(|f| f.name.as_str())
        .filter(|n| !n.is_empty());
    let fg_pid = terminal.foreground.as_ref().map(|f| f.pid);
    let fg_is_shell = is_interactive_shell_prompt(terminal);

    let hook = crate::api::metadata::parse_agent_hook(terminal).filter(|h| {
        if h.state.is_empty() {
            return false;
        }
        // Owner check: if hook recorded owner_pid and foreground pid differs (e.g. returned to shell), ignore stale hook.
        !matches!((h.owner_pid, fg_pid), (Some(hp), Some(fp)) if fg_is_shell && hp != fp)
    });

    let osc = terminal.status.as_ref();

    // Priority 1: interactive shell with no active non-released hook ignores stale OSC 7501.
    if fg_is_shell && hook.is_none() {
        return None;
    }

    let seen = seen_turn(terminal).max(looked);
    let turn_unseen = seen.map_or(terminal.turn > 0, |seen| terminal.turn > seen);

    // Priority 2: active hook is authoritative (Combined if OSC 7501 also present).
    if let Some(hook) = hook {
        let base_state = match hook.state.as_str() {
            "working" => State::Working,
            "blocked" | "error" => State::Blocked,
            "idle" => {
                if turn_unseen {
                    State::Done
                } else {
                    State::Idle
                }
            }
            _ => State::Unknown,
        };
        let authority = if osc.is_some() {
            SourceAuthority::Combined
        } else {
            SourceAuthority::Hook
        };
        let warning = osc.and_then(|s| {
            let osc_state = osc_state(s, turn_unseen);
            (osc_state != base_state).then(|| {
                format!(
                    "hook state '{}' overrides osc7501 state '{}'",
                    base_state.text(),
                    osc_state.text()
                )
            })
        });
        return Some(Detection {
            state: base_state,
            kind: canonical(&hook.agent),
            authority,
            warning,
        });
    }

    // Priority 3: OSC 7501 terminal.status.
    if let Some(status) = osc {
        let state = osc_state(status, turn_unseen);
        let kind = if status.app.is_empty() {
            fg_name
                .map(str::to_owned)
                .or_else(|| terminal.argv.first().map(|a| program_name(a)))
                .unwrap_or_default()
        } else {
            canonical(&status.app)
        };
        return Some(Detection {
            state,
            kind,
            authority: SourceAuthority::Osc7501,
            warning: None,
        });
    }

    // Priority 4: known foreground executable without hook or OSC 7501.
    if let Some(name) = fg_name
        && let Some(kind) = kind_from_executable(name)
    {
        return Some(Detection {
            state: State::Unknown,
            kind: kind.to_owned(),
            authority: SourceAuthority::Foreground,
            warning: None,
        });
    }

    None
}

fn osc_state(status: &hc::Status, turn_unseen: bool) -> State {
    match status.state.as_str() {
        "working" => State::Working,
        "blocked" | "error" => State::Blocked,
        _ => {
            if turn_unseen {
                State::Done
            } else {
                State::Idle
            }
        }
    }
}

pub fn rollup(states: impl IntoIterator<Item = State>) -> Option<State> {
    states.into_iter().max_by_key(|s| s.priority())
}

pub fn label(terminal: &hc::Terminal) -> Option<String> {
    detect(terminal, None)
        .map(|d| d.kind)
        .filter(|k| !k.is_empty())
}

fn program_name(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_owned()
}

pub fn canonical(app: &str) -> String {
    crate::ime::agent(app)
        .map(str::to_owned)
        .unwrap_or_else(|| app.to_owned())
}

pub fn strip_activity(title: &str) -> &str {
    let mut chars = title.chars();
    let Some(first) = chars.next() else {
        return title;
    };
    let spinner = ('\u{2800}'..='\u{28FF}').contains(&first) || "·✢✳✶✻✽◐◓◑◒".contains(first);
    let rest = chars.as_str();
    if spinner && (rest.is_empty() || rest.starts_with(char::is_whitespace)) {
        rest.trim_start()
    } else {
        title
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn agent(word: &str, turn: u64, seen: Option<&str>) -> hc::Terminal {
        hc::Terminal {
            status: Some(hc::Status {
                state: word.into(),
                app: "claude-code".into(),
                ..hc::Status::default()
            }),
            turn,
            labels: seen
                .map(|s| BTreeMap::from([(SEEN.to_owned(), s.to_owned())]))
                .unwrap_or_default(),
            ..hc::Terminal::default()
        }
    }

    #[test]
    fn states_follow_the_app() {
        assert_eq!(state(&hc::Terminal::default(), None), None);
        assert_eq!(
            state(&agent("working", 1, Some("0")), None),
            Some(State::Working)
        );
        assert_eq!(
            state(&agent("error", 1, Some("1")), None),
            Some(State::Blocked)
        );
        assert_eq!(
            state(&agent("blocked", 1, Some("1")), None),
            Some(State::Blocked)
        );
        assert_eq!(state(&agent("idle", 2, Some("1")), None), Some(State::Done));
        assert_eq!(state(&agent("done", 2, Some("2")), None), Some(State::Idle));
        assert_eq!(
            state(&agent("idle", 2, Some("1")), Some(2)),
            Some(State::Idle)
        );
        assert_eq!(state(&agent("idle", 0, None), None), Some(State::Idle));
        assert_eq!(state(&agent("idle", 3, None), None), Some(State::Done));
    }

    #[test]
    fn rollups_take_the_most_urgent() {
        assert_eq!(
            rollup([State::Idle, State::Done, State::Working]),
            Some(State::Done)
        );
        assert_eq!(
            rollup([State::Working, State::Blocked]),
            Some(State::Blocked)
        );
        assert_eq!(rollup([]), None);
    }

    #[test]
    fn labels_and_titles() {
        assert_eq!(label(&agent("idle", 0, None)).as_deref(), Some("claude"));
        assert_eq!(strip_activity("⠋ building"), "building");
        assert_eq!(strip_activity("✳ Claude"), "Claude");
        assert_eq!(strip_activity("plain"), "plain");
        assert_eq!(State::Done.icon(StatusIndicators::Symbols), "✓");
    }

    #[test]
    fn fusion_truth_table_covers_all_four_priorities() {
        // Priority 1: interactive shell + no hook ignores stale OSC 7501.
        let mut stale_osc = agent("working", 2, Some("1"));
        stale_osc.argv = vec!["/bin/zsh".into(), "-l".into()];
        stale_osc.foreground = Some(hc::Foreground {
            pid: 100,
            name: "zsh".into(),
            argv: vec!["zsh".into()],
            cwd: "/tmp".into(),
        });
        assert_eq!(detect(&stale_osc, None), None);

        // Non-interactive shell script (`sh -c ...`) keeps live OSC 7501.
        let mut script_fg = agent("working", 2, Some("1"));
        script_fg.foreground = Some(hc::Foreground {
            pid: 101,
            name: "sh".into(),
            argv: vec!["sh".into(), "-c".into(), "printf ...".into()],
            cwd: "/tmp".into(),
        });
        let d = detect(&script_fg, None).unwrap();
        assert_eq!(d.authority, SourceAuthority::Osc7501);
        assert_eq!(d.state, State::Working);

        let mut script_term = agent("idle", 2, Some("1"));
        script_term.argv = vec!["/bin/sh".into(), "-c".into(), "printf ...".into()];
        script_term.foreground = Some(hc::Foreground {
            pid: 102,
            name: "sh".into(),
            argv: vec![],
            cwd: "/tmp".into(),
        });
        let d = detect(&script_term, None).unwrap();
        assert_eq!(d.authority, SourceAuthority::Osc7501);
        assert_eq!(d.state, State::Done);

        // `#!/bin/sh` wrapper script with positional script path keeps live OSC 7501.
        let mut wrapper_script = agent("idle", 1, Some("1"));
        wrapper_script.status.as_mut().unwrap().app = "maki".into();
        wrapper_script.foreground = Some(hc::Foreground {
            pid: 205,
            name: "bash".into(),
            argv: vec!["/bin/sh".into(), "/tmp/bin/maki".into()],
            cwd: "/tmp".into(),
        });
        let d = detect(&wrapper_script, None).unwrap();
        assert_eq!(d.authority, SourceAuthority::Osc7501);
        assert_eq!(d.kind, "maki");

        // Interactive shell with `-o vi` still suppresses stale OSC 7501.
        let mut vi_shell = agent("working", 2, Some("1"));
        vi_shell.foreground = Some(hc::Foreground {
            pid: 206,
            name: "sh".into(),
            argv: vec!["sh".into(), "-o".into(), "vi".into()],
            cwd: "/tmp".into(),
        });
        assert_eq!(detect(&vi_shell, None), None);

        // Priority 2: active hook overrides OSC 7501 (Combined).
        let mut combined = agent("working", 2, Some("1"));
        combined.labels.insert(
            crate::api::metadata::LABEL_AGENT_HOOK.into(),
            r#"{"source":"claude-hook","agent":"claude","state":"idle","updated_ms":1}"#.into(),
        );
        let d = detect(&combined, None).unwrap();
        assert_eq!(d.state, State::Done);
        assert_eq!(d.authority, SourceAuthority::Combined);
        assert!(d.warning.is_some());

        // Hook alone.
        let mut hook_only = hc::Terminal::default();
        hook_only.labels.insert(
            crate::api::metadata::LABEL_AGENT_HOOK.into(),
            r#"{"source":"custom","agent":"codex","state":"blocked","updated_ms":1}"#.into(),
        );
        let d = detect(&hook_only, None).unwrap();
        assert_eq!(d.state, State::Blocked);
        assert_eq!(d.kind, "codex");
        assert_eq!(d.authority, SourceAuthority::Hook);

        // Priority 3: OSC 7501 alone.
        let d = detect(&agent("working", 1, Some("0")), None).unwrap();
        assert_eq!(d.authority, SourceAuthority::Osc7501);

        // Priority 4: known foreground executable without hook or OSC 7501.
        for &(kind, cmd) in KNOWN_AGENTS {
            let t = hc::Terminal {
                foreground: Some(hc::Foreground {
                    pid: 42,
                    name: cmd.into(),
                    argv: vec![cmd.into()],
                    cwd: "/tmp".into(),
                }),
                ..hc::Terminal::default()
            };
            let d = detect(&t, None).unwrap();
            assert_eq!(d.state, State::Unknown);
            assert_eq!(d.kind, kind);
            assert_eq!(d.authority, SourceAuthority::Foreground);
        }
    }

    #[test]
    fn canonical_and_default_command_handle_aliases() {
        assert_eq!(canonical("antigravity"), "agy");
        assert_eq!(canonical("antigravity-cli"), "agy");
        assert_eq!(canonical("Antigravity"), "agy");
        assert_eq!(canonical("claude-code"), "claude");
        assert_eq!(canonical("cursor-agent"), "cursor");
        assert_eq!(canonical("kiro-cli"), "kiro");
        assert_eq!(canonical("hermes-agent"), "hermes");
        assert_eq!(canonical("custom"), "custom");

        assert_eq!(default_command("agy"), Some("agy"));
        assert_eq!(default_command("antigravity"), Some("agy"));
        assert_eq!(default_command("claude-code"), Some("claude"));
        assert_eq!(default_command("unknown"), None);

        let term = hc::Terminal {
            status: Some(hc::Status {
                state: "idle".into(),
                app: "antigravity".into(),
                ..hc::Status::default()
            }),
            ..hc::Terminal::default()
        };
        let det = detect(&term, None).expect("detected");
        assert_eq!(det.kind, "agy");
        assert_eq!(det.state, State::Idle);
    }
}
