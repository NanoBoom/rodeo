use super::{pane_io, pane_layout};
use crate::api::{CliContext, CliOutcome};

pub const HELP: &str = "usage:
  rodeo pane list [--workspace <workspace_id>]
  rodeo pane current [--pane ID | --current]
  rodeo pane get <pane_id>
  rodeo pane layout [--pane ID | --current]
  rodeo pane process-info [--pane ID | --current]
  rodeo pane neighbor --direction left|right|up|down [--pane ID | --current]
  rodeo pane edges [--pane ID | --current]
  rodeo pane focus (--direction left|right|up|down [--pane ID | --current] | --pane ID)
  rodeo pane resize --direction left|right|up|down [--amount FLOAT] [--pane ID | --current]
  rodeo pane zoom [<pane_id> | --pane ID | --current] [--toggle | --on | --off]
  rodeo pane rename <pane_id> (<label> | --clear)
  rodeo pane input [<pane_id> | --pane ID | --current] --right-click herdr|pane
  rodeo pane split [<pane_id> | --pane ID | --current] --direction right|down [--ratio FLOAT] [--cwd PATH] [--env KEY=VALUE]... [--right-click herdr|pane] [--focus] [--no-focus]
  rodeo pane swap (--direction left|right|up|down [--pane ID | --current] | --source-pane ID --target-pane ID)
  rodeo pane move <pane_id> (--tab ID --split right|down [--target-pane ID] [--ratio FLOAT] | --new-tab [--workspace ID] [--label TEXT] | --new-workspace [--label TEXT] [--tab-label TEXT]) [--focus | --no-focus]
  rodeo pane close <pane_id>
  rodeo pane read <pane_id> [--source visible|recent|recent-unwrapped|detection] [--lines N] [--format text|ansi] [--ansi] [--raw]
  rodeo pane send-text <pane_id> <text>
  rodeo pane send-keys <pane_id> <key> [key ...]
  rodeo pane run <pane_id> <command>
  rodeo pane wait-output <pane_id> (--match TEXT | --regex PATTERN) [--source visible|recent|recent-unwrapped] [--lines N] [--timeout MS] [--raw]
  rodeo pane report-agent <pane_id> --source ID --agent LABEL --state idle|working|blocked|unknown [--message TEXT] [--seq N] [--agent-session-id ID] [--agent-session-path PATH] [-- RESUME_CMD...]
  rodeo pane report-agent-session <pane_id> --source ID --agent LABEL [--seq N] [--agent-session-id ID] [--agent-session-path PATH] [--session-start-source SRC] [-- RESUME_CMD...]
  rodeo pane release-agent <pane_id> --source ID --agent LABEL [--seq N]
  rodeo pane report-metadata <pane_id> --source ID [--agent LABEL] [--applies-to-source ID] [--title TEXT|--clear-title] [--display-agent TEXT|--clear-display-agent] [--state-label S=T]... [--clear-state-labels] [--token K=V]... [--clear-token K]... [--seq N] [--ttl-ms N]";

pub async fn handle(ctx: &CliContext, args: &[String]) -> CliOutcome {
    let Some((sub, rest)) = args.split_first() else {
        return CliOutcome::UsageError(HELP.to_owned());
    };
    if matches!(sub.as_str(), "-h" | "--help" | "help") {
        return CliOutcome::Help(HELP.to_owned());
    }
    match sub.as_str() {
        "list" | "current" | "get" | "layout" | "process-info" | "neighbor" | "edges" | "focus"
        | "resize" | "zoom" | "rename" | "input" | "split" | "swap" | "move" | "close" => {
            pane_layout::handle(ctx, sub, rest).await
        }
        "read"
        | "send-text"
        | "send-keys"
        | "run"
        | "wait-output"
        | "report-agent"
        | "report-agent-session"
        | "release-agent"
        | "report-metadata" => pane_io::handle(ctx, sub, rest).await,
        other => CliOutcome::UsageError(format!("unknown pane subcommand: {other}\n\n{HELP}")),
    }
}
