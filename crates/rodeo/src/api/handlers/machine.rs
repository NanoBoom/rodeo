use std::fmt::Write as _;
use std::io::IsTerminal;

use serde::Serialize;

use crate::api::hc_ops::{ApiErr, connect_hc, resolve_machine};
use crate::api::{ArgCursor, ArgItem, CliContext, CliOutcome, err};

const HELP: &str = "usage:
  rodeo machine list [--json]
  rodeo machine status [<label-or-id>] [--json]
  rodeo machine reconnect <label-or-id>
  rodeo machine add [<ssh-target>] [--label <name>] [--remote-session <name>] [--via <cmd>] [--temp] [--install]
  rodeo machine rename <label-or-id> --label <new-name>
  rodeo machine remove <label-or-id>
  rodeo machine enable <label-or-id>   (reserved; not supported on hc yet)
  rodeo machine disable <label-or-id>  (reserved; not supported on hc yet)";

#[derive(Debug, Serialize)]
struct MachineListRow<'a> {
    id: &'a str,
    name: &'a str,
    label: &'a str,
    target: &'a str,
    session: &'a str,
    host: &'a str,
    version: &'a str,
    state: &'a str,
    connected: bool,
    temporary: bool,
    via: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    why: Option<&'a str>,
}

#[derive(Debug, Serialize)]
struct MachineStatusRow<'a> {
    id: &'a str,
    name: &'a str,
    label: &'a str,
    status: &'a str,
    connected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

pub async fn handle(ctx: &CliContext, args: &[String]) -> CliOutcome {
    let Some((sub, rest)) = args.split_first() else {
        return CliOutcome::UsageError(HELP.to_owned());
    };
    if matches!(sub.as_str(), "-h" | "--help" | "help") {
        return CliOutcome::Help(HELP.to_owned());
    }
    if ctx.machine.is_some() {
        return CliOutcome::UsageError("machine commands cannot be used with --machine".into());
    }
    match sub.as_str() {
        "list" => list(ctx, rest).await,
        "status" => status(ctx, rest).await,
        "reconnect" => reconnect(ctx, rest).await,
        "add" => add(ctx, rest).await,
        "rename" => rename(ctx, rest).await,
        "remove" | "rm" => remove(ctx, rest).await,
        "enable" => reserved_toggle("enable", rest),
        "disable" => reserved_toggle("disable", rest),
        other => CliOutcome::UsageError(format!("unknown machine subcommand: {other}\n\n{HELP}")),
    }
}

fn parse_single_selector(
    rest: &[String],
    usage: &str,
    help_text: &str,
) -> Result<String, CliOutcome> {
    let mut cursor = ArgCursor::new(rest);
    let mut selector: Option<String> = None;
    let mut after_sep = false;
    while let Some(item) = cursor.next_item() {
        match item {
            ArgItem::Help => return Err(CliOutcome::Help(help_text.to_owned())),
            ArgItem::Separator => {
                after_sep = true;
            }
            ArgItem::Flag { name, .. } => {
                return Err(CliOutcome::UsageError(format!(
                    "unknown argument: {name}\n{usage}"
                )));
            }
            ArgItem::Positional(val) if !after_sep && val.starts_with('-') => {
                return Err(CliOutcome::UsageError(format!(
                    "unknown argument: {val}\n{usage}"
                )));
            }
            ArgItem::Positional(val) if selector.is_none() => {
                selector = Some(val.to_owned());
            }
            ArgItem::Positional(_) => {
                return Err(CliOutcome::UsageError(usage.to_owned()));
            }
        }
    }
    selector.ok_or_else(|| CliOutcome::UsageError(usage.to_owned()))
}

fn machine_id(m: &hc::MachineView) -> &str {
    if m.id.is_empty() { &m.name } else { &m.id }
}

async fn list(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:machine:list";
    let json = match rest {
        [] => false,
        [flag] if flag == "--json" => true,
        [flag] if matches!(flag.as_str(), "-h" | "--help" | "help") => {
            return CliOutcome::Help(HELP.to_owned());
        }
        _ => return CliOutcome::UsageError("usage: rodeo machine list [--json]".into()),
    };
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let machines = match client.machines().await {
        Ok(m) => m,
        Err(e) => return ApiErr::new(err::HC_ERROR, e.to_string()).into_outcome(id),
    };
    if json {
        let rows: Vec<_> = machines
            .iter()
            .map(|m| MachineListRow {
                id: machine_id(m),
                name: &m.name,
                label: &m.name,
                target: &m.target,
                session: m.session.as_deref().unwrap_or("default"),
                host: &m.host,
                version: &m.version,
                state: &m.state,
                connected: m.is_connected(),
                temporary: m.temporary,
                via: m.via,
                why: m.why.as_deref(),
            })
            .collect();
        return CliOutcome::RawText(format!(
            "{}\n",
            serde_json::to_string_pretty(&rows).unwrap_or_default()
        ));
    }
    if machines.is_empty() {
        return CliOutcome::RawText("No saved SSH machines.\n".to_owned());
    }
    let mut out = String::new();
    for m in &machines {
        let session = m.session.as_deref().unwrap_or("default");
        let _ = writeln!(out, "{}\t{}\t{}\t{}", m.name, m.target, session, m.state);
    }
    CliOutcome::RawText(out)
}

async fn status(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:machine:status";
    let mut cursor = ArgCursor::new(rest);
    let mut json = false;
    let mut selector: Option<String> = None;
    let mut after_sep = false;
    while let Some(item) = cursor.next_item() {
        match item {
            ArgItem::Help => return CliOutcome::Help(HELP.to_owned()),
            ArgItem::Separator => {
                after_sep = true;
            }
            ArgItem::Flag {
                name: "--json",
                inline,
            } => {
                if let Err(out) = ArgCursor::expect_no_value("--json", inline) {
                    return out;
                }
                json = true;
            }
            ArgItem::Flag { name, .. } => {
                return CliOutcome::UsageError(format!(
                    "unknown argument: {name}\nusage: rodeo machine status [<label-or-id>] [--json]"
                ));
            }
            ArgItem::Positional(val) if !after_sep && val.starts_with('-') => {
                return CliOutcome::UsageError(format!(
                    "unknown argument: {val}\nusage: rodeo machine status [<label-or-id>] [--json]"
                ));
            }
            ArgItem::Positional(val) if selector.is_none() => {
                selector = Some(val.to_owned());
            }
            ArgItem::Positional(_) => {
                return CliOutcome::UsageError(
                    "usage: rodeo machine status [<label-or-id>] [--json]".into(),
                );
            }
        }
    }
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let machines = match client.machines().await {
        Ok(m) => m,
        Err(e) => return ApiErr::new(err::HC_ERROR, e.to_string()).into_outcome(id),
    };
    let selected: Vec<&hc::MachineView> = match selector.as_deref() {
        Some(sel) => match resolve_machine(&machines, sel) {
            Ok(m) => vec![m],
            Err(msg) => {
                return CliOutcome::Failure {
                    stdout: None,
                    stderr: Some(format!("rodeo: {msg}\n")),
                };
            }
        },
        None => machines.iter().collect(),
    };
    let any_disconnected = selected.iter().any(|m| !m.is_connected());
    let output = if json {
        let rows: Vec<_> = selected
            .iter()
            .map(|m| {
                let connected = m.is_connected();
                let error = (!connected).then(|| m.why.clone().unwrap_or_else(|| m.state.clone()));
                MachineStatusRow {
                    id: machine_id(m),
                    name: &m.name,
                    label: &m.name,
                    status: if connected { "reachable" } else { &m.state },
                    connected,
                    error,
                }
            })
            .collect();
        format!(
            "{}\n",
            serde_json::to_string_pretty(&rows).unwrap_or_default()
        )
    } else if selected.is_empty() {
        "No saved SSH machines.\n".to_owned()
    } else {
        let mut out = String::new();
        for m in &selected {
            let status_label = if m.is_connected() {
                "reachable"
            } else {
                &m.state
            };
            let _ = writeln!(out, "{}\t{}\t{}", machine_id(m), m.name, status_label);
            if !m.is_connected()
                && let Some(why) = &m.why
            {
                let _ = writeln!(out, "  {}", crate::system_notify::clean(why));
            }
        }
        out
    };
    if any_disconnected {
        CliOutcome::Failure {
            stdout: Some(output),
            stderr: None,
        }
    } else {
        CliOutcome::RawText(output)
    }
}

async fn reconnect(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:machine:reconnect";
    let selector =
        match parse_single_selector(rest, "usage: rodeo machine reconnect <label-or-id>", HELP) {
            Ok(sel) => sel,
            Err(out) => return out,
        };
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let machines = match client.machines().await {
        Ok(m) => m,
        Err(e) => return ApiErr::new(err::HC_ERROR, e.to_string()).into_outcome(id),
    };
    let name = match resolve_machine(&machines, &selector) {
        Ok(m) => m.name.clone(),
        Err(msg) => {
            return CliOutcome::Failure {
                stdout: None,
                stderr: Some(format!("rodeo: {msg}\n")),
            };
        }
    };
    match client.machine_connect(&name).await {
        Ok(view) if view.is_connected() => {
            return CliOutcome::RawText(format!("reconnected {}\n", view.name));
        }
        Ok(view) => {
            let detail = view.why.as_deref().unwrap_or(&view.state);
            if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
                return CliOutcome::Failure {
                    stdout: None,
                    stderr: Some(format!(
                        "rodeo: machine '{name}' is not reachable ({detail}); run `hc machine login {name}` in an interactive terminal\n"
                    )),
                };
            }
        }
        Err(err_connect) => {
            if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
                return CliOutcome::Failure {
                    stdout: None,
                    stderr: Some(format!(
                        "rodeo: cannot reconnect '{name}': {err_connect}; run `hc machine login {name}` in an interactive terminal\n"
                    )),
                };
            }
        }
    }
    let Some(bin) = hc::find_hc(&ctx.env).await else {
        return CliOutcome::Failure {
            stdout: None,
            stderr: Some(format!("rodeo: {}\n", hc::HcError::NoBinary)),
        };
    };
    let status = match ctx
        .env
        .command(&bin)
        .args(["machine", "login", "--", &name])
        .status()
        .await
    {
        Ok(s) => s,
        Err(error) => {
            return CliOutcome::Failure {
                stdout: None,
                stderr: Some(format!("rodeo: failed to run hc machine login: {error}\n")),
            };
        }
    };
    if !status.success() {
        return CliOutcome::Failure {
            stdout: None,
            stderr: Some(format!("rodeo: hc machine login failed ({status})\n")),
        };
    }
    match client.machine_connect(&name).await {
        Ok(view) if view.is_connected() => {
            CliOutcome::RawText(format!("reconnected {}\n", view.name))
        }
        Ok(view) => CliOutcome::Failure {
            stdout: None,
            stderr: Some(format!(
                "rodeo: machine '{}' is {}\n",
                view.name,
                view.why.as_deref().unwrap_or(&view.state)
            )),
        },
        Err(e) => CliOutcome::Failure {
            stdout: None,
            stderr: Some(format!("rodeo: cannot reconnect '{name}': {e}\n")),
        },
    }
}

async fn add(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let mut cursor = ArgCursor::new(rest);
    let mut target: Option<String> = None;
    let mut label: Option<String> = None;
    let mut remote_session: Option<String> = None;
    let mut via: Option<String> = None;
    let mut temp = false;
    let mut install = false;
    let mut after_sep = false;
    while let Some(item) = cursor.next_item() {
        match item {
            ArgItem::Help => return CliOutcome::Help(HELP.to_owned()),
            ArgItem::Separator => {
                after_sep = true;
            }
            ArgItem::Flag {
                name: "--label" | "--name",
                inline,
            } => {
                let val = match cursor.take_value("--label", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                if val.trim().is_empty() {
                    return CliOutcome::UsageError("--label requires a non-empty value".into());
                }
                label = Some(val.to_owned());
            }
            ArgItem::Flag {
                name: "--remote-session" | "--session",
                inline,
            } => {
                let val = match cursor.take_value("--remote-session", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                if val.trim().is_empty() {
                    return CliOutcome::UsageError(
                        "--remote-session requires a non-empty value".into(),
                    );
                }
                remote_session = Some(val.to_owned());
            }
            ArgItem::Flag {
                name: "--via",
                inline,
            } => {
                let val = match cursor.take_value("--via", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                if val.trim().is_empty() {
                    return CliOutcome::UsageError("--via requires a non-empty command".into());
                }
                via = Some(val.to_owned());
            }
            ArgItem::Flag {
                name: "--temp",
                inline,
            } => {
                if let Err(out) = ArgCursor::expect_no_value("--temp", inline) {
                    return out;
                }
                temp = true;
            }
            ArgItem::Flag {
                name: "--install",
                inline,
            } => {
                if let Err(out) = ArgCursor::expect_no_value("--install", inline) {
                    return out;
                }
                install = true;
            }
            ArgItem::Flag { name, .. } => {
                return CliOutcome::UsageError(format!("unknown argument: {name}\n\n{HELP}"));
            }
            ArgItem::Positional(val) if !after_sep && val.starts_with('-') => {
                return CliOutcome::UsageError(format!("unknown argument: {val}\n\n{HELP}"));
            }
            ArgItem::Positional(val) if target.is_none() => {
                target = Some(val.to_owned());
            }
            ArgItem::Positional(val) => {
                return CliOutcome::UsageError(format!("unexpected argument: {val}\n\n{HELP}"));
            }
        }
    }
    if target.is_none() && via.is_none() {
        return CliOutcome::UsageError(format!(
            "machine add requires <ssh-target> or --via <cmd>\n\n{HELP}"
        ));
    }
    if via.is_some() && label.is_none() {
        return CliOutcome::UsageError("--via requires --label <name>".into());
    }
    let Some(bin) = hc::find_hc(&ctx.env).await else {
        return CliOutcome::Failure {
            stdout: None,
            stderr: Some(format!("rodeo: {}\n", hc::HcError::NoBinary)),
        };
    };
    let mut args = vec!["machine".to_owned(), "add".to_owned()];
    if let Some(name) = label {
        args.extend(["--name".to_owned(), name]);
    }
    if let Some(sess) = remote_session {
        args.extend(["--session".to_owned(), sess]);
    }
    if let Some(cmd) = via {
        args.extend(["--via".to_owned(), cmd]);
    }
    if temp {
        args.push("--temp".to_owned());
    }
    if install {
        args.push("--install".to_owned());
    }
    if let Some(t) = target {
        args.push("--".to_owned());
        args.push(t);
    }
    match ctx.env.command(&bin).args(&args).status().await {
        Ok(status) if status.success() => CliOutcome::Silent,
        Ok(status) => CliOutcome::Failure {
            stdout: None,
            stderr: Some(format!("rodeo: hc machine add failed ({status})\n")),
        },
        Err(error) => CliOutcome::Failure {
            stdout: None,
            stderr: Some(format!("rodeo: failed to run hc machine add: {error}\n")),
        },
    }
}

async fn rename(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:machine:rename";
    let mut cursor = ArgCursor::new(rest);
    let mut selector: Option<String> = None;
    let mut label: Option<String> = None;
    let mut after_sep = false;
    while let Some(item) = cursor.next_item() {
        match item {
            ArgItem::Help => return CliOutcome::Help(HELP.to_owned()),
            ArgItem::Separator => {
                after_sep = true;
            }
            ArgItem::Flag {
                name: "--label" | "--name",
                inline,
            } => {
                let val = match cursor.take_value("--label", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                if val.trim().is_empty() {
                    return CliOutcome::UsageError("--label requires a non-empty value".into());
                }
                label = Some(val.to_owned());
            }
            ArgItem::Flag { name, .. } => {
                return CliOutcome::UsageError(format!(
                    "unknown argument: {name}\nusage: rodeo machine rename <label-or-id> --label <new-name>"
                ));
            }
            ArgItem::Positional(val) if !after_sep && val.starts_with('-') => {
                return CliOutcome::UsageError(format!(
                    "unknown argument: {val}\nusage: rodeo machine rename <label-or-id> --label <new-name>"
                ));
            }
            ArgItem::Positional(val) if selector.is_none() => {
                selector = Some(val.to_owned());
            }
            ArgItem::Positional(_) => {
                return CliOutcome::UsageError(
                    "usage: rodeo machine rename <label-or-id> --label <new-name>".into(),
                );
            }
        }
    }
    let (Some(selector), Some(new_name)) = (selector, label) else {
        return CliOutcome::UsageError(
            "usage: rodeo machine rename <label-or-id> --label <new-name>".into(),
        );
    };
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let machines = match client.machines().await {
        Ok(m) => m,
        Err(e) => return ApiErr::new(err::HC_ERROR, e.to_string()).into_outcome(id),
    };
    let old_name = match resolve_machine(&machines, &selector) {
        Ok(m) => m.name.clone(),
        Err(msg) => {
            return CliOutcome::Failure {
                stdout: None,
                stderr: Some(format!("rodeo: {msg}\n")),
            };
        }
    };
    match client.machine_rename(&old_name, &new_name).await {
        Ok(updated) => CliOutcome::RawText(format!("renamed {old_name} to {}\n", updated.name)),
        Err(e) => ApiErr::new(err::HC_ERROR, e.to_string()).into_outcome(id),
    }
}

async fn remove(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:machine:remove";
    let selector =
        match parse_single_selector(rest, "usage: rodeo machine remove <label-or-id>", HELP) {
            Ok(sel) => sel,
            Err(out) => return out,
        };
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let machines = match client.machines().await {
        Ok(m) => m,
        Err(e) => return ApiErr::new(err::HC_ERROR, e.to_string()).into_outcome(id),
    };
    let name = match resolve_machine(&machines, &selector) {
        Ok(m) => m.name.clone(),
        Err(msg) => {
            return CliOutcome::Failure {
                stdout: None,
                stderr: Some(format!("rodeo: {msg}\n")),
            };
        }
    };
    match client.machine_rm(&name).await {
        Ok(()) => CliOutcome::RawText(format!("removed {name}\n")),
        Err(e) => ApiErr::new(err::HC_ERROR, e.to_string()).into_outcome(id),
    }
}

fn reserved_toggle(action: &str, rest: &[String]) -> CliOutcome {
    let usage = format!("usage: rodeo machine {action} <label-or-id>");
    let help =
        format!("{usage}\n\nReserved interface: machine {action} is not supported on hc yet.");
    if matches!(rest.first().map(String::as_str), Some("help")) && rest.len() == 1 {
        return CliOutcome::Help(help);
    }
    if let Err(out) = parse_single_selector(rest, &usage, &help) {
        return out;
    }
    CliOutcome::api_err(
        format!("cli:machine:{action}"),
        err::UNSUPPORTED_OPERATION,
        "machine enable/disable is not supported on hc yet; use `rodeo machine add` or `rodeo machine remove`",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mv(name: &str, id: &str) -> hc::MachineView {
        hc::MachineView {
            name: name.to_owned(),
            id: id.to_owned(),
            ..hc::MachineView::default()
        }
    }

    #[test]
    fn reserved_toggle_validates_args_and_returns_unsupported() {
        assert_eq!(reserved_toggle("enable", &["--help".into()]).exit_code(), 0);
        assert_eq!(
            reserved_toggle("enable", &["box".into(), "--help".into()]).exit_code(),
            0
        );
        assert_eq!(reserved_toggle("enable", &[]).exit_code(), 2);
        assert_eq!(
            reserved_toggle("disable", &["a".into(), "b".into()]).exit_code(),
            2
        );
        let out = reserved_toggle("enable", &["box".into()]);
        assert_eq!(out.exit_code(), 1);
        assert!(matches!(
            out,
            CliOutcome::ApiError { code, .. } if code == err::UNSUPPORTED_OPERATION
        ));
    }

    #[test]
    fn shared_resolve_machine_handles_name_id_and_ambiguity() {
        let list = vec![mv("build", "id-1"), mv("prod", "id-2")];
        assert_eq!(resolve_machine(&list, "build").unwrap().id, "id-1");
        assert_eq!(resolve_machine(&list, "id-2").unwrap().name, "prod");
        assert!(resolve_machine(&list, "missing").is_err());

        let dup = vec![mv("box", "1"), mv("box", "2")];
        assert!(
            resolve_machine(&dup, "box")
                .unwrap_err()
                .contains("ambiguous")
        );
    }
}
