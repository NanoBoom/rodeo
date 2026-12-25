use serde_json::json;

use crate::api::attach;
use crate::api::ctl::CtlClient;
use crate::api::hc_ops::{ApiErr, connect_hc, hc_address, load_doc};
use crate::api::{ArgCursor, ArgItem, CliContext, CliOutcome, err};

const HELP: &str = "usage:
  rodeo terminal attach <target> [--takeover]
  rodeo terminal title set <title>
  rodeo terminal title clear";

pub async fn handle(ctx: &CliContext, args: &[String]) -> CliOutcome {
    let Some((sub, rest)) = args.split_first() else {
        return CliOutcome::UsageError(HELP.to_owned());
    };
    if matches!(sub.as_str(), "-h" | "--help" | "help") {
        return CliOutcome::Help(HELP.to_owned());
    }
    if ctx.machine.is_some() {
        return CliOutcome::UsageError("terminal commands cannot be used with --machine".into());
    }
    match sub.as_str() {
        "attach" => attach_cmd(ctx, rest).await,
        "title" => title_cmd(ctx, rest).await,
        other => CliOutcome::UsageError(format!("unknown terminal subcommand: {other}\n\n{HELP}")),
    }
}

async fn attach_cmd(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:terminal:attach";
    let mut cursor = ArgCursor::new(rest);
    let mut target: Option<String> = None;
    let mut takeover = false;
    let mut after_sep = false;
    while let Some(item) = cursor.next_item() {
        match item {
            ArgItem::Help => return CliOutcome::Help(HELP.to_owned()),
            ArgItem::Separator => {
                after_sep = true;
            }
            ArgItem::Flag {
                name: "--takeover",
                inline,
            } => {
                if let Err(out) = ArgCursor::expect_no_value("--takeover", inline) {
                    return out;
                }
                takeover = true;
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
    let Some(target) = target else {
        return CliOutcome::UsageError(format!("terminal attach requires <target>\n\n{HELP}"));
    };
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let address = match resolve_attach_target(&client, &target).await {
        Ok(addr) => addr,
        Err(e) => return e.into_outcome(id),
    };
    match attach::attach_terminal(&client, &address, takeover).await {
        Ok(()) => CliOutcome::Silent,
        Err(e) => ApiErr::new(err::HC_ERROR, e).into_outcome(id),
    }
}

async fn resolve_attach_target(client: &hc::Client, target: &str) -> Result<String, ApiErr> {
    if let Ok(term) = client.get(target).await {
        return Ok(term.address);
    }
    let (machine, local_id) = crate::ids::split(target);
    if machine == Some("") || local_id.is_empty() {
        return Err(ApiErr::new(
            err::INVALID_TARGET,
            format!("unknown terminal or pane: {target}"),
        ));
    }
    if let Ok((doc, _)) = load_doc(client, machine).await
        && let Some(loc) = doc.pane(local_id)
        && let Some(addr) = loc.node.address()
    {
        return Ok(hc_address(addr, machine));
    }
    Err(ApiErr::new(
        err::INVALID_TARGET,
        format!("unknown terminal or pane: {target}"),
    ))
}

async fn title_cmd(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let Some((sub, tail)) = rest.split_first() else {
        return CliOutcome::UsageError(HELP.to_owned());
    };
    if matches!(sub.as_str(), "-h" | "--help" | "help") {
        return CliOutcome::Help(HELP.to_owned());
    }
    match sub.as_str() {
        "set" => title_set(ctx, tail).await,
        "clear" => title_clear(ctx, tail).await,
        other => CliOutcome::UsageError(format!(
            "unknown terminal title subcommand: {other}\n\n{HELP}"
        )),
    }
}

async fn title_set(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:terminal:title:set";
    let mut cursor = ArgCursor::new(rest);
    let mut title: Option<String> = None;
    while let Some(item) = cursor.next_item() {
        match item {
            ArgItem::Help => return CliOutcome::Help(HELP.to_owned()),
            ArgItem::Separator => {}
            ArgItem::Positional(val) if title.is_none() => title = Some(val.to_owned()),
            ArgItem::Positional(val) => {
                return CliOutcome::UsageError(format!("unexpected argument: {val}\n\n{HELP}"));
            }
            ArgItem::Flag { name, .. } => {
                return CliOutcome::UsageError(format!("unknown argument: {name}\n\n{HELP}"));
            }
        }
    }
    let Some(raw) = title else {
        return CliOutcome::UsageError(format!("terminal title set requires <title>\n\n{HELP}"));
    };
    let Some(clean) = config::sanitize_title(&raw) else {
        return ApiErr::new(err::INVALID_ARGUMENT, "window title is empty").into_outcome(id);
    };
    let Some(ctl) = CtlClient::connect(ctx).await else {
        return CliOutcome::ok_json(
            id,
            json!({
                "type": "client_window_title",
                "changed": false,
                "reason": "no_foreground_client",
            }),
        );
    };
    match ctl.set_window_title(Some(clean)).await {
        Ok((changed, reason)) => CliOutcome::ok_json(
            id,
            json!({
                "type": "client_window_title",
                "changed": changed,
                "reason": reason,
            }),
        ),
        Err(msg) => ApiErr::new(err::HC_ERROR, msg).into_outcome(id),
    }
}

async fn title_clear(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:terminal:title:clear";
    if rest
        .first()
        .is_some_and(|a| matches!(a.as_str(), "-h" | "--help" | "help"))
    {
        return CliOutcome::Help(HELP.to_owned());
    }
    if !rest.is_empty() {
        return CliOutcome::UsageError(format!("unexpected argument: {}\n\n{HELP}", rest[0]));
    }
    let Some(ctl) = CtlClient::connect(ctx).await else {
        return CliOutcome::ok_json(
            id,
            json!({
                "type": "client_window_title",
                "changed": false,
                "reason": "no_foreground_client",
            }),
        );
    };
    match ctl.set_window_title(None).await {
        Ok((changed, reason)) => CliOutcome::ok_json(
            id,
            json!({
                "type": "client_window_title",
                "changed": changed,
                "reason": reason,
            }),
        ),
        Err(msg) => ApiErr::new(err::HC_ERROR, msg).into_outcome(id),
    }
}
