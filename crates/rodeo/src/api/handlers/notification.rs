use config::ToastDelivery;
use serde_json::json;

use crate::api::ctl::CtlClient;
use crate::api::hc_ops::ApiErr;
use crate::api::{
    ArgCursor, ArgItem, CliContext, CliOutcome, CtlNotificationSound, CtlToastPosition, err,
};
use crate::sound::Sounds;

const MAX_TITLE_CHARS: usize = 80;
const MAX_BODY_CHARS: usize = 240;

const HELP: &str = "usage:
  rodeo notification show <title> [--body TEXT] [--position top-left|top-right|bottom-left|bottom-right] [--sound none|done|request]";

pub async fn handle(ctx: &CliContext, args: &[String]) -> CliOutcome {
    let Some((sub, rest)) = args.split_first() else {
        return CliOutcome::UsageError(HELP.to_owned());
    };
    if matches!(sub.as_str(), "-h" | "--help" | "help") {
        return CliOutcome::Help(HELP.to_owned());
    }
    if ctx.machine.is_some() {
        return CliOutcome::UsageError(
            "notification commands cannot be used with --machine".into(),
        );
    }
    match sub.as_str() {
        "show" => show(ctx, rest).await,
        other => CliOutcome::UsageError(format!(
            "unknown notification subcommand: {other}\n\n{HELP}"
        )),
    }
}

fn sanitize(raw: &str, max_chars: usize) -> Option<String> {
    let spaced: String = raw
        .chars()
        .filter_map(|c| {
            if matches!(c, '\r' | '\n' | '\t') {
                Some(' ')
            } else if c.is_control() {
                None
            } else {
                Some(c)
            }
        })
        .collect();
    let collapsed = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    Some(collapsed.chars().take(max_chars).collect())
}

fn parse_position(raw: &str) -> Result<CtlToastPosition, CliOutcome> {
    match raw {
        "top-left" => Ok(CtlToastPosition::TopLeft),
        "top-right" => Ok(CtlToastPosition::TopRight),
        "bottom-left" => Ok(CtlToastPosition::BottomLeft),
        "bottom-right" => Ok(CtlToastPosition::BottomRight),
        other => Err(CliOutcome::UsageError(format!(
            "invalid --position '{other}' (expected top-left, top-right, bottom-left, or bottom-right)\n\n{HELP}"
        ))),
    }
}

fn parse_sound(raw: &str) -> Result<CtlNotificationSound, CliOutcome> {
    match raw {
        "none" => Ok(CtlNotificationSound::None),
        "done" => Ok(CtlNotificationSound::Done),
        "request" => Ok(CtlNotificationSound::Request),
        other => Err(CliOutcome::UsageError(format!(
            "invalid --sound '{other}' (expected none, done, or request)\n\n{HELP}"
        ))),
    }
}

async fn show(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:notification:show";
    let mut cursor = ArgCursor::new(rest);
    let mut title: Option<String> = None;
    let mut body: Option<String> = None;
    let mut position: Option<CtlToastPosition> = None;
    let mut sound = CtlNotificationSound::None;
    while let Some(item) = cursor.next_item() {
        match item {
            ArgItem::Help => return CliOutcome::Help(HELP.to_owned()),
            ArgItem::Separator => {}
            ArgItem::Flag {
                name: "--body",
                inline,
            } => {
                let val = match cursor.take_value("--body", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                body = Some(val.to_owned());
            }
            ArgItem::Flag {
                name: "--position",
                inline,
            } => {
                let val = match cursor.take_value("--position", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                position = match parse_position(val) {
                    Ok(p) => Some(p),
                    Err(out) => return out,
                };
            }
            ArgItem::Flag {
                name: "--sound",
                inline,
            } => {
                let val = match cursor.take_value("--sound", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                sound = match parse_sound(val) {
                    Ok(s) => s,
                    Err(out) => return out,
                };
            }
            ArgItem::Flag { name, .. } => {
                return CliOutcome::UsageError(format!("unknown argument: {name}\n\n{HELP}"));
            }
            ArgItem::Positional(val) if title.is_none() => {
                title = Some(val.to_owned());
            }
            ArgItem::Positional(val) => {
                return CliOutcome::UsageError(format!("unexpected argument: {val}\n\n{HELP}"));
            }
        }
    }
    let Some(raw_title) = title else {
        return CliOutcome::UsageError(format!("notification show requires <title>\n\n{HELP}"));
    };
    let Some(title) = sanitize(&raw_title, MAX_TITLE_CHARS) else {
        return ApiErr::new(err::INVALID_ARGUMENT, "notification title is empty").into_outcome(id);
    };
    let body = body.as_deref().and_then(|b| sanitize(b, MAX_BODY_CHARS));

    if let Some(ctl) = CtlClient::connect(ctx).await {
        return match ctl.show_notification(title, body, position, sound).await {
            Ok((shown, reason)) => CliOutcome::ok_json(
                id,
                json!({
                    "type": "notification_show",
                    "shown": shown,
                    "reason": reason,
                }),
            ),
            Err(msg) => ApiErr::new(err::HC_ERROR, msg).into_outcome(id),
        };
    }

    let (shown, reason) = match ctx.config.ui.toast.delivery {
        ToastDelivery::Off => (false, "disabled"),
        ToastDelivery::Herdr | ToastDelivery::Terminal => (false, "no_foreground_client"),
        ToastDelivery::System => {
            let testing = ctx.env.get("NEXTEST").is_some() || std::env::var_os("NEXTEST").is_some();
            let delivered = if testing {
                true
            } else {
                crate::system_notify::show_sync(&title, body.as_deref().unwrap_or(""))
            };
            if !delivered {
                (false, "delivery_failed")
            } else {
                if let Some(snd) = sound.to_config()
                    && ctx.config.ui.sound.allows(None)
                    && !Sounds::from_env(&ctx.env).muted
                {
                    let dir = ctx.paths.config_dir();
                    let custom = ctx.config.ui.sound.path_for(snd, dir);
                    Sounds::play_sync(snd, custom);
                }
                (true, "shown")
            }
        }
    };
    CliOutcome::ok_json(
        id,
        json!({
            "type": "notification_show",
            "shown": shown,
            "reason": reason,
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_strips_control_chars_trims_and_truncates() {
        assert_eq!(sanitize("  \x1b]0;hi\x07  ", 80).as_deref(), Some("]0;hi"));
        assert_eq!(
            sanitize("line1\n  line2\t!", 80).as_deref(),
            Some("line1 line2 !")
        );
        assert_eq!(sanitize("\x07   \x07", 80), None);
        assert_eq!(sanitize("   ", 80), None);
        let long = "a".repeat(100);
        assert_eq!(sanitize(&long, 80).unwrap().len(), 80);
    }
}
