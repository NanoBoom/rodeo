use std::ffi::OsString;

use ratatui::style::Color;
use ratatui::text::Line;

use crate::api::ApiGroup;
use crate::brand::{self, Ink};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Run {
        session: Option<String>,
    },
    Api {
        session: Option<String>,
        machine: Option<String>,
        group: ApiGroup,
        args: Vec<String>,
    },
    Help,
    Version,
    DefaultConfig,
    ConfigCheck,
    ResetKeys,
}

pub const TITLE: &str = "a terminal UI for herdr-core";

pub const USAGE: &str = "usage:
  rodeo [--session <name>]   open rodeo on an hc session
  rodeo [--session <name>] [--machine <name>] <command> ...
  rodeo --default-config     print the default config
  rodeo config check         check the config file
  rodeo config reset-keys    remove [keys] from the config (keeps a backup)
  rodeo --help | --version

commands:
  workspace | worktree       workspaces and git worktrees
  tab | pane | agent         tabs, panes (layout, I/O, hooks), and agents
  terminal | notification    attach, window title, and notifications (show)
  status | api | completion  status, snapshot, and shell completions
  server | machine           stop/reload-config and manage hc machines

Run `rodeo <command> --help` for subcommands and options.

Detach with the detach key (prefix+q). Terminals keep running in hc.";

pub fn help(color: bool) -> String {
    let ink = color.then_some(Ink {
        text: Color::Reset,
        accent: brand::RUST,
    });
    let wordmark = brand::wordmark(ink.unwrap_or(Ink::PLAIN));
    framed(&format!(
        "{}\n\n{USAGE}",
        lockup(&[wordmark, Line::from(TITLE)], ink)
    ))
}

pub fn version() -> String {
    format!("rodeo {}", env!("CARGO_PKG_VERSION"))
}

fn framed(text: &str) -> String {
    let lines: Vec<String> = text
        .lines()
        .map(|line| {
            if line.is_empty() {
                String::new()
            } else {
                format!("  {line}")
            }
        })
        .collect();
    format!("\n{}\n", lines.join("\n"))
}

fn lockup(beside: &[Line<'_>], ink: Option<Ink>) -> String {
    brand::ansi(
        &brand::lockup(beside, ink.unwrap_or(Ink::PLAIN)),
        ink.is_some(),
    )
}

pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Command, String> {
    let args: Vec<String> = args
        .into_iter()
        .map(|a| {
            a.into_string()
                .map_err(|a| format!("argument is not UTF-8: {}", a.to_string_lossy()))
        })
        .collect::<Result<_, _>>()?;
    let mut session = None;
    let mut machine = None;
    let mut rest = args.iter();
    let mut command = None;
    while let Some(arg) = rest.next() {
        let next = match arg.as_str() {
            "-h" | "--help" => Command::Help,
            "-V" | "--version" => Command::Version,
            "--default-config" => Command::DefaultConfig,
            "--session" => {
                let name = rest.next().ok_or("--session needs a name")?;
                session = Some(name.clone());
                continue;
            }
            "--machine" => {
                let name = rest.next().ok_or("--machine needs a name")?;
                machine = Some(name.clone());
                continue;
            }
            "workspace" | "worktree" | "tab" | "pane" | "agent" | "terminal" | "notification"
            | "status" | "api" | "completion" | "completions" | "server" | "machine" => {
                if command.is_some() {
                    return Err("give one command at a time".into());
                }
                let group = match arg.as_str() {
                    "workspace" => ApiGroup::Workspace,
                    "worktree" => ApiGroup::Worktree,
                    "tab" => ApiGroup::Tab,
                    "pane" => ApiGroup::Pane,
                    "agent" => ApiGroup::Agent,
                    "terminal" => ApiGroup::Terminal,
                    "notification" => ApiGroup::Notification,
                    "status" => ApiGroup::Status,
                    "api" => ApiGroup::Api,
                    "completion" | "completions" => ApiGroup::Completion,
                    "server" => ApiGroup::Server,
                    "machine" => ApiGroup::Machine,
                    _ => unreachable!(),
                };
                validate_opt("--session", session.as_deref())?;
                validate_opt("--machine", machine.as_deref())?;
                return Ok(Command::Api {
                    session,
                    machine,
                    group,
                    args: rest.cloned().collect(),
                });
            }
            "config" => match rest.next().map(String::as_str) {
                Some("check") => Command::ConfigCheck,
                Some("reset-keys") => Command::ResetKeys,
                Some(other) => return Err(format!("unknown config command: {other}")),
                None => return Err("config needs a command: check or reset-keys".into()),
            },
            other => {
                if let Some(name) = other.strip_prefix("--session=") {
                    session = Some(name.to_owned());
                    continue;
                }
                if let Some(name) = other.strip_prefix("--machine=") {
                    machine = Some(name.to_owned());
                    continue;
                }
                return Err(format!("unknown argument: {other}"));
            }
        };
        if command.replace(next).is_some() {
            return Err("give one command at a time".into());
        }
    }
    validate_opt("--session", session.as_deref())?;
    validate_opt("--machine", machine.as_deref())?;
    if machine.is_some() {
        return Err(
            "--machine requires a workspace, worktree, tab, pane, agent, status, or api command"
                .into(),
        );
    }
    Ok(command.unwrap_or(Command::Run { session }))
}

fn validate_opt(flag: &str, value: Option<&str>) -> Result<(), String> {
    if let Some(name) = value
        && name.trim().is_empty()
    {
        return Err(format!("{flag} needs a name"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str]) -> Result<Command, String> {
        parse(args.iter().map(OsString::from))
    }

    const VERSION: &str = env!("CARGO_PKG_VERSION");

    #[test]
    fn version_is_one_plain_line() {
        assert_eq!(super::version(), format!("rodeo {VERSION}"));
    }

    #[test]
    fn plain_help_is_framed_and_indented() {
        let out = super::help(false);
        let lines: Vec<&str> = out.split('\n').collect();
        assert_eq!(lines[0], "");
        assert_eq!(lines[1], "      ██▄▄██");
        assert_eq!(lines[2], "  █▄  ██████  ▄█");
        assert_eq!(lines[3], "   ▀▀▀▀▀▀▀▀▀▀▀▀    rodeo▍");
        assert_eq!(lines[4], format!("       ████        {TITLE}"));
        assert_eq!(lines[6], "       ████");
        assert_eq!(lines[7], "");
        assert_eq!(lines[8], "  usage:");
        assert_eq!(
            lines[9],
            "    rodeo [--session <name>]   open rodeo on an hc session"
        );
        assert_eq!(lines[15], "");
        assert_eq!(lines[16], "  commands:");
        assert!(lines[17].contains("workspace") && lines[17].contains("worktree"));
        assert!(
            lines[18].contains("tab") && lines[18].contains("pane") && lines[18].contains("agent")
        );
        assert!(lines[19].contains("terminal") && lines[19].contains("notification"));
        assert!(
            lines[20].contains("status")
                && lines[20].contains("api")
                && lines[20].contains("completion")
        );
        assert!(lines[21].contains("server") && lines[21].contains("machine"));
        assert_eq!(lines[22], "");
        assert_eq!(
            lines[23],
            "  Run `rodeo <command> --help` for subcommands and options."
        );
        assert_eq!(lines[24], "");
        assert_eq!(
            lines[25],
            "  Detach with the detach key (prefix+q). Terminals keep running in hc."
        );
        assert_eq!(lines[26], "");
        assert_eq!(lines.len(), 27);
    }

    #[test]
    fn colored_help_paints_the_brand_rust() {
        let rust = "\x1b[38;2;232;103;60m";
        let out = help(true);
        let lines: Vec<&str> = out.split('\n').collect();
        assert_eq!(lines[2], "  █▄  \x1b[48;2;232;103;60m▀▀▀▀▀▀\x1b[49m  ▄█");
        assert_eq!(
            lines[3],
            format!("   ▀▀▀▀▀▀▀▀▀▀▀▀    \x1b[1mrodeo\x1b[0m{rust}▍\x1b[0m")
        );
        assert_eq!(
            lines[4],
            format!("       {rust}████\x1b[39m        {TITLE}")
        );
        assert!(out.ends_with("running in hc.\n"));
    }

    #[test]
    fn commands_parse() {
        assert_eq!(run(&[]), Ok(Command::Run { session: None }));
        assert_eq!(
            run(&["--session", "work"]),
            Ok(Command::Run {
                session: Some("work".into())
            })
        );
        assert_eq!(
            run(&["--session=work"]),
            Ok(Command::Run {
                session: Some("work".into())
            })
        );
        assert_eq!(run(&["config", "check"]), Ok(Command::ConfigCheck));
        assert_eq!(run(&["config", "reset-keys"]), Ok(Command::ResetKeys));
        assert_eq!(run(&["--default-config"]), Ok(Command::DefaultConfig));
        assert_eq!(run(&["-V"]), Ok(Command::Version));
        assert!(run(&["--session"]).is_err());
        assert!(run(&["config"]).is_err());
        assert!(run(&["--nope"]).is_err());
        assert!(run(&["--help", "--version"]).is_err());
        assert!(run(&["--machine", "box"]).is_err());
        assert!(run(&["--machine="]).is_err());
        assert_eq!(
            run(&[
                "--session=work",
                "--machine",
                "box",
                "pane",
                "read",
                "p1",
                "--help"
            ]),
            Ok(Command::Api {
                session: Some("work".into()),
                machine: Some("box".into()),
                group: ApiGroup::Pane,
                args: vec!["read".into(), "p1".into(), "--help".into()],
            })
        );
        assert_eq!(
            run(&["workspace", "list"]),
            Ok(Command::Api {
                session: None,
                machine: None,
                group: ApiGroup::Workspace,
                args: vec!["list".into()],
            })
        );
        assert_eq!(
            run(&["agent", "explain", "--help"]),
            Ok(Command::Api {
                session: None,
                machine: None,
                group: ApiGroup::Agent,
                args: vec!["explain".into(), "--help".into()],
            })
        );
        for (input, expected) in [
            (&["terminal", "title", "clear"][..], ApiGroup::Terminal),
            (&["notification", "show", "hi"][..], ApiGroup::Notification),
            (&["status", "--json"][..], ApiGroup::Status),
            (&["api", "snapshot"][..], ApiGroup::Api),
            (&["completion", "zsh"][..], ApiGroup::Completion),
            (&["completions", "bash"][..], ApiGroup::Completion),
            (&["server", "reload-config"][..], ApiGroup::Server),
            (&["machine", "list"][..], ApiGroup::Machine),
        ] {
            let Ok(Command::Api { group, .. }) = run(input) else {
                panic!("expected Api command for {input:?}");
            };
            assert_eq!(group, expected);
        }
    }
}
