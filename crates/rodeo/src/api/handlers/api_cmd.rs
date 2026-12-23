use serde_json::json;

use crate::api::backend::{ViewBackend, default_view_snapshot};
use crate::api::hc_ops::{
    WorkspaceBuildCtx, build_agent_info, build_layout_snapshot, build_pane_info, build_tab_info,
    build_workspace_info, connect_hc, detect_all_workspace_worktrees, load_doc, load_meta,
    load_terminals, view_active_space, view_active_tab, view_focused_pane,
};
use crate::api::metadata::now_ms;
use crate::api::{CliContext, CliOutcome};

const HELP: &str = "usage:
  rodeo api snapshot";

pub async fn handle(ctx: &CliContext, args: &[String]) -> CliOutcome {
    let Some((sub, rest)) = args.split_first() else {
        return CliOutcome::UsageError(HELP.to_owned());
    };
    if matches!(sub.as_str(), "-h" | "--help" | "help") {
        return CliOutcome::Help(HELP.to_owned());
    }
    match sub.as_str() {
        "snapshot" => snapshot(ctx, rest).await,
        other => CliOutcome::UsageError(format!("unknown api subcommand: {other}\n\n{HELP}")),
    }
}

async fn snapshot(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:api:snapshot";
    if rest
        .first()
        .is_some_and(|a| matches!(a.as_str(), "-h" | "--help" | "help"))
    {
        return CliOutcome::Help(HELP.to_owned());
    }
    if !rest.is_empty() {
        return CliOutcome::UsageError(format!("unexpected argument: {}\n\n{HELP}", rest[0]));
    }
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let is_remote = ctx.machine.is_some();
    let (doc_res, meta_res, term_res, view) = tokio::join!(
        load_doc(&client, ctx.machine.as_deref()),
        load_meta(&client, ctx.machine.as_deref()),
        load_terminals(&client, ctx.machine.as_deref()),
        async {
            if is_remote {
                default_view_snapshot()
            } else {
                ViewBackend::connect(ctx).await.get_view().await
            }
        }
    );
    let ((doc, _), (meta, _), terminals) = match (doc_res, meta_res, term_res) {
        (Ok(d), Ok(m), Ok(t)) => (d, m, t),
        (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => {
            return e.into_outcome(id);
        }
    };
    let worktrees =
        detect_all_workspace_worktrees(&client, ctx.machine.as_deref(), &doc, &terminals).await;
    let home = if is_remote {
        String::new()
    } else {
        ctx.env_var("HOME").unwrap_or_default()
    };
    let now = now_ms();
    let bctx = WorkspaceBuildCtx {
        doc: &doc,
        terminals: &terminals,
        meta: &meta,
        view: &view,
        home: &home,
        now_ms: now,
    };

    let (focused_workspace_id, focused_tab_id, focused_pane_id) = if is_remote {
        (None, None, None)
    } else {
        let space = view_active_space(&doc, &view);
        let tab = space.and_then(|s| view_active_tab(&view, s));
        let pane = view_focused_pane(&doc, &view);
        (space.map(|s| s.id.clone()), tab.map(|t| t.id.clone()), pane)
    };

    let mut workspaces = Vec::with_capacity(doc.spaces.len());
    let mut tabs = Vec::new();
    let mut panes = Vec::new();
    let mut layouts = Vec::new();
    let mut agents = Vec::new();
    for (idx, space) in doc.spaces.iter().enumerate() {
        let mut ws = build_workspace_info(&bctx, space, idx + 1, worktrees.get(&space.id).cloned());
        if is_remote {
            ws.focused = false;
        }
        workspaces.push(ws);
        for tab in &space.tabs {
            let mut tab_info = build_tab_info(&doc, &terminals, &view, space, tab);
            let mut layout = build_layout_snapshot(&ctx.config, &view, space, tab);
            if is_remote {
                tab_info.focused = false;
                layout.focused_pane_id.clear();
                for lp in &mut layout.panes {
                    lp.focused = false;
                }
            }
            tabs.push(tab_info);
            layouts.push(layout);
            for pane in tab.panes() {
                if let Some(mut info) = build_pane_info(&doc, &terminals, &view, &pane.id, now) {
                    if is_remote {
                        info.focused = false;
                    }
                    panes.push(info);
                }
                if let Some(mut agent) = build_agent_info(&doc, &terminals, &view, &pane.id, now) {
                    if is_remote {
                        agent.focused = false;
                    }
                    agents.push(agent);
                }
            }
        }
    }

    CliOutcome::ok_json(
        id,
        json!({
            "type": "session_snapshot",
            "snapshot": {
                "version": env!("CARGO_PKG_VERSION"),
                "session": ctx.session,
                "machine": ctx.machine,
                "focused_workspace_id": focused_workspace_id,
                "focused_tab_id": focused_tab_id,
                "focused_pane_id": focused_pane_id,
                "workspaces": workspaces,
                "tabs": tabs,
                "panes": panes,
                "layouts": layouts,
                "agents": agents,
            }
        }),
    )
}
