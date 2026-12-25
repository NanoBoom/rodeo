use doc::{Document, Node, Tab};
use serde_json::json;

use crate::api::backend::ViewBackend;
use crate::api::hc_ops::{
    ApiErr, SpawnPaneSpec, build_pane_info, build_tab_info, canonical_id, connect_hc, doc_edit_cas,
    find_workspace_group_members, fresh_ids, gc_workspace_meta, hc_address, load_doc,
    load_doc_terminals, load_space_terminals, load_spaces_first_terminals, load_tab_terminals,
    load_terminal_map, needs_live_cwd, resolve_new_cwd, spawn_pane_terminal, view_active_space,
    view_focused_pane,
};
use crate::api::metadata::now_ms;
use crate::api::{ArgCursor, ArgItem, CliContext, CliOutcome, ViewMutation, err};
use crate::terminal_env;

const HELP: &str = "usage:
  rodeo tab list [--workspace <workspace_id>]
  rodeo tab create [--workspace <workspace_id>] [--cwd PATH] [--label TEXT] [--env KEY=VALUE]... [--focus] [--no-focus]
  rodeo tab get <tab_id>
  rodeo tab focus <tab_id>
  rodeo tab rename <tab_id> <label>
  rodeo tab close <tab_id>";

pub async fn handle(ctx: &CliContext, args: &[String]) -> CliOutcome {
    let Some((sub, rest)) = args.split_first() else {
        return CliOutcome::UsageError(HELP.to_owned());
    };
    if matches!(sub.as_str(), "-h" | "--help" | "help") {
        return CliOutcome::Help(HELP.to_owned());
    }
    match sub.as_str() {
        "list" => list(ctx, rest).await,
        "create" => create(ctx, rest).await,
        "get" => get(ctx, rest).await,
        "focus" => focus(ctx, rest).await,
        "rename" => rename(ctx, rest).await,
        "close" => close(ctx, rest).await,
        other => CliOutcome::UsageError(format!("unknown tab subcommand: {other}\n\n{HELP}")),
    }
}

async fn list(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:tab:list";
    let mut filter_ws = None;
    let mut cursor = ArgCursor::new(rest);
    while let Some(item) = cursor.next_item() {
        match item {
            ArgItem::Help => return CliOutcome::Help(HELP.to_owned()),
            ArgItem::Flag {
                name: "--workspace",
                inline,
            } => {
                let val = match cursor.take_value("--workspace", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                match canonical_id(val, ctx.machine.as_deref()) {
                    Ok(ws) => filter_ws = Some(ws),
                    Err(e) => return e.into_outcome(id),
                }
            }
            ArgItem::Flag { name, .. } => {
                return CliOutcome::UsageError(format!(
                    "unknown argument for tab list: {name}\n\n{HELP}"
                ));
            }
            ArgItem::Positional(other) => {
                return CliOutcome::UsageError(format!(
                    "unknown argument for tab list: {other}\n\n{HELP}"
                ));
            }
            ArgItem::Separator => {
                return CliOutcome::UsageError(format!("unexpected '--' for tab list\n\n{HELP}"));
            }
        }
    }
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let backend = ViewBackend::connect(ctx).await;
    let (doc, _) = match load_doc(&client, ctx.machine.as_deref()).await {
        Ok(d) => d,
        Err(e) => return e.into_outcome(id),
    };
    if let Some(ws) = &filter_ws
        && doc.space(ws).is_none()
    {
        return ApiErr::new(
            err::WORKSPACE_NOT_FOUND,
            format!("workspace '{ws}' not found"),
        )
        .into_outcome(id);
    }
    let (terminals, view) = tokio::join!(
        async {
            if let Some(ws) = &filter_ws {
                load_space_terminals(
                    &client,
                    ctx.machine.as_deref(),
                    doc.space(ws).expect("validated workspace"),
                )
                .await
            } else {
                load_doc_terminals(&client, ctx.machine.as_deref(), &doc).await
            }
        },
        backend.get_view()
    );
    let mut tabs = Vec::new();
    for space in &doc.spaces {
        if let Some(ws) = &filter_ws
            && &space.id != ws
        {
            continue;
        }
        for tab in &space.tabs {
            tabs.push(build_tab_info(&doc, &terminals, &view, space, tab));
        }
    }
    CliOutcome::ok_json(id, json!({ "type": "tab_list", "tabs": tabs }))
}

async fn create(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:tab:create";
    let mut workspace = None;
    let mut cwd = None;
    let mut label = String::new();
    let mut user_env = Vec::new();
    let mut focus = false;
    let mut cursor = ArgCursor::new(rest);
    while let Some(item) = cursor.next_item() {
        match item {
            ArgItem::Help => return CliOutcome::Help(HELP.to_owned()),
            ArgItem::Flag {
                name: "--workspace",
                inline,
            } => {
                let val = match cursor.take_value("--workspace", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                match canonical_id(val, ctx.machine.as_deref()) {
                    Ok(ws) => workspace = Some(ws),
                    Err(e) => return e.into_outcome(id),
                }
            }
            ArgItem::Flag {
                name: "--cwd",
                inline,
            } => {
                cwd = match cursor.take_value("--cwd", inline) {
                    Ok(v) => Some(v),
                    Err(out) => return out,
                };
            }
            ArgItem::Flag {
                name: "--label",
                inline,
            } => match cursor.take_value("--label", inline) {
                Ok(v) => v.clone_into(&mut label),
                Err(out) => return out,
            },
            ArgItem::Flag {
                name: "--env",
                inline,
            } => {
                let val = match cursor.take_value("--env", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                match terminal_env::validate_env_pair(val) {
                    Ok(pair) => user_env.push(pair),
                    Err(e) => return CliOutcome::UsageError(e),
                }
            }
            ArgItem::Flag {
                name: "--focus",
                inline,
            } => {
                if let Err(out) = ArgCursor::expect_no_value("--focus", inline) {
                    return out;
                }
                focus = true;
            }
            ArgItem::Flag {
                name: "--no-focus",
                inline,
            } => {
                if let Err(out) = ArgCursor::expect_no_value("--no-focus", inline) {
                    return out;
                }
                focus = false;
            }
            ArgItem::Flag { name, .. } => {
                return CliOutcome::UsageError(format!(
                    "unknown argument for tab create: {name}\n\n{HELP}"
                ));
            }
            ArgItem::Positional(other) => {
                return CliOutcome::UsageError(format!(
                    "unknown argument for tab create: {other}\n\n{HELP}"
                ));
            }
            ArgItem::Separator => {
                return CliOutcome::UsageError(format!("unexpected '--' for tab create\n\n{HELP}"));
            }
        }
    }
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let backend = ViewBackend::connect(ctx).await;
    let (doc, _) = match load_doc(&client, ctx.machine.as_deref()).await {
        Ok(d) => d,
        Err(e) => return e.into_outcome(id),
    };
    let view = backend.get_view().await;
    let ws_id = match workspace.or_else(|| view_active_space(&doc, &view).map(|s| s.id.clone())) {
        Some(ws) if doc.space(&ws).is_some() => ws,
        Some(ws) => {
            return ApiErr::new(
                err::WORKSPACE_NOT_FOUND,
                format!("workspace '{ws}' not found"),
            )
            .into_outcome(id);
        }
        None => {
            return ApiErr::new(err::WORKSPACE_NOT_FOUND, "no active workspace found")
                .into_outcome(id);
        }
    };
    let terminals = if needs_live_cwd(ctx, cwd) {
        let focused_addr = view_focused_pane(&doc, &view)
            .and_then(|pid| doc.pane(&pid)?.node.address().map(str::to_owned));
        load_terminal_map(&client, ctx.machine.as_deref(), focused_addr.as_deref()).await
    } else {
        std::collections::BTreeMap::new()
    };
    let resolved_cwd = resolve_new_cwd(ctx, &doc, &terminals, &view, cwd, None, Some(&ws_id));
    let (_, tab_id, pane_id) = fresh_ids(&doc);
    let spec = SpawnPaneSpec {
        workspace_id: &ws_id,
        tab_id: &tab_id,
        pane_id: &pane_id,
        cwd: resolved_cwd,
        user_env: &user_env,
        right_click: None,
        size: (view.area_width.max(2), view.area_height.max(1)),
    };
    let (ws_c, tab_c, pane_c, label_c) = (ws_id.clone(), tab_id.clone(), pane_id.clone(), label);
    let (updated_doc, new_doc_addr) = match spawn_pane_terminal(
        &client,
        &backend,
        ctx,
        &spec,
        move |doc: &mut Document, addr: &str| {
            doc.new_tab(
                &ws_c,
                Tab::new(&tab_c, &label_c, Node::terminal(&pane_c, addr)),
                None,
            )
            .map_err(|_| {
                ApiErr::new(
                    err::WORKSPACE_NOT_FOUND,
                    format!("workspace '{ws_c}' not found"),
                )
            })
        },
    )
    .await
    {
        Ok(r) => r,
        Err(e) => return e.into_outcome(id),
    };
    if focus {
        let _ = backend
            .apply_view(
                ViewMutation::FocusPane {
                    space_id: ws_id.clone(),
                    tab_id: tab_id.clone(),
                    pane_id: pane_id.clone(),
                },
                &updated_doc,
            )
            .await;
    }
    let (view, terminals) = tokio::join!(
        backend.get_view(),
        load_terminal_map(&client, ctx.machine.as_deref(), Some(&new_doc_addr))
    );
    let space = updated_doc.space(&ws_id).expect("workspace exists");
    let tab = space.tab(&tab_id).expect("tab exists");
    let tab_info = build_tab_info(&updated_doc, &terminals, &view, space, tab);
    let pane_info = build_pane_info(&updated_doc, &terminals, &view, &pane_id, now_ms());
    CliOutcome::ok_json(
        id,
        json!({
            "type": "tab_created",
            "tab": tab_info,
            "root_pane": pane_info,
        }),
    )
}

async fn get(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:tab:get";
    if rest
        .first()
        .is_some_and(|a| matches!(a.as_str(), "-h" | "--help"))
    {
        return CliOutcome::Help(HELP.to_owned());
    }
    if rest.len() != 1 {
        return CliOutcome::UsageError(format!("tab get requires <tab_id>\n\n{HELP}"));
    }
    let tab_id = match canonical_id(&rest[0], ctx.machine.as_deref()) {
        Ok(id) => id,
        Err(e) => return e.into_outcome(id),
    };
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let backend = ViewBackend::connect(ctx).await;
    let (doc, _) = match load_doc(&client, ctx.machine.as_deref()).await {
        Ok(d) => d,
        Err(e) => return e.into_outcome(id),
    };
    let Some(space) = doc.space_of(&tab_id) else {
        return ApiErr::new(err::TAB_NOT_FOUND, format!("tab '{tab_id}' not found"))
            .into_outcome(id);
    };
    let tab = space.tab(&tab_id).expect("tab exists in space");
    let (terminals, view) = tokio::join!(
        load_tab_terminals(&client, ctx.machine.as_deref(), tab),
        backend.get_view()
    );
    let info = build_tab_info(&doc, &terminals, &view, space, tab);
    CliOutcome::ok_json(id, json!({ "type": "tab_info", "tab": info }))
}

async fn focus(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:tab:focus";
    if rest
        .first()
        .is_some_and(|a| matches!(a.as_str(), "-h" | "--help"))
    {
        return CliOutcome::Help(HELP.to_owned());
    }
    if rest.len() != 1 {
        return CliOutcome::UsageError(format!("tab focus requires <tab_id>\n\n{HELP}"));
    }
    let tab_id = match canonical_id(&rest[0], ctx.machine.as_deref()) {
        Ok(id) => id,
        Err(e) => return e.into_outcome(id),
    };
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let backend = ViewBackend::connect(ctx).await;
    let (doc, _) = match load_doc(&client, ctx.machine.as_deref()).await {
        Ok(d) => d,
        Err(e) => return e.into_outcome(id),
    };
    let Some(space) = doc.space_of(&tab_id) else {
        return ApiErr::new(err::TAB_NOT_FOUND, format!("tab '{tab_id}' not found"))
            .into_outcome(id);
    };
    if let Err(e) = backend
        .apply_view(
            ViewMutation::FocusTab {
                space_id: space.id.clone(),
                tab_id: tab_id.clone(),
            },
            &doc,
        )
        .await
    {
        return ApiErr::new(err::HC_ERROR, e).into_outcome(id);
    }
    let space = doc.space_of(&tab_id).expect("space exists");
    let tab = space.tab(&tab_id).expect("tab exists");
    let (view, terminals) = tokio::join!(
        backend.get_view(),
        load_tab_terminals(&client, ctx.machine.as_deref(), tab)
    );
    let info = build_tab_info(&doc, &terminals, &view, space, tab);
    CliOutcome::ok_json(id, json!({ "type": "tab_info", "tab": info }))
}

async fn rename(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:tab:rename";
    if rest
        .first()
        .is_some_and(|a| matches!(a.as_str(), "-h" | "--help"))
    {
        return CliOutcome::Help(HELP.to_owned());
    }
    if rest.len() < 2 {
        return CliOutcome::UsageError(format!("tab rename requires <tab_id> <label>\n\n{HELP}"));
    }
    let tab_id = match canonical_id(&rest[0], ctx.machine.as_deref()) {
        Ok(id) => id,
        Err(e) => return e.into_outcome(id),
    };
    let label = rest[1..].join(" ");
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let backend = ViewBackend::connect(ctx).await;
    let tab_c = tab_id.clone();
    let label_c = label.clone();
    let (doc, ()) = match doc_edit_cas(&client, ctx.machine.as_deref(), |doc| {
        doc.rename_tab(&tab_c, &label_c)
            .map_err(|_| ApiErr::new(err::TAB_NOT_FOUND, format!("tab '{tab_c}' not found")))
    })
    .await
    {
        Ok(r) => r,
        Err(e) => return e.into_outcome(id),
    };
    let space = doc.space_of(&tab_id).expect("space exists");
    let tab = space.tab(&tab_id).expect("tab exists");
    let (terminals, view) = tokio::join!(
        load_tab_terminals(&client, ctx.machine.as_deref(), tab),
        backend.get_view()
    );
    let info = build_tab_info(&doc, &terminals, &view, space, tab);
    CliOutcome::ok_json(id, json!({ "type": "tab_info", "tab": info }))
}

async fn close(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:tab:close";
    if rest
        .first()
        .is_some_and(|a| matches!(a.as_str(), "-h" | "--help"))
    {
        return CliOutcome::Help(HELP.to_owned());
    }
    if rest.len() != 1 {
        return CliOutcome::UsageError(format!("tab close requires <tab_id>\n\n{HELP}"));
    }
    let tab_id = match canonical_id(&rest[0], ctx.machine.as_deref()) {
        Ok(id) => id,
        Err(e) => return e.into_outcome(id),
    };
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let (doc, _) = match load_doc(&client, ctx.machine.as_deref()).await {
        Ok(d) => d,
        Err(e) => return e.into_outcome(id),
    };
    let Some(space) = doc.space_of(&tab_id) else {
        return ApiErr::new(err::TAB_NOT_FOUND, format!("tab '{tab_id}' not found"))
            .into_outcome(id);
    };
    if space.tabs.len() == 1 && ctx.config.ui.confirm_close {
        let terminals = load_spaces_first_terminals(&client, ctx.machine.as_deref(), &doc).await;
        if find_workspace_group_members(
            &client,
            &doc,
            &terminals,
            ctx.machine.as_deref(),
            &space.id,
        )
        .await
        .is_some()
        {
            return ApiErr::new(
                err::CONFIRMATION_REQUIRED,
                format!(
                    "closing last tab '{tab_id}' would close parent worktree workspace '{}'",
                    space.id
                ),
            )
            .into_outcome(id);
        }
    }
    let tab_c = tab_id.clone();
    let (_, closed) = match doc_edit_cas(&client, ctx.machine.as_deref(), |doc| {
        doc.close_tab(&tab_c)
            .map_err(|_| ApiErr::new(err::TAB_NOT_FOUND, format!("tab '{tab_c}' not found")))
    })
    .await
    {
        Ok(r) => r,
        Err(e) => return e.into_outcome(id),
    };
    for addr in closed.terminals {
        let _ = client
            .kill(&hc_address(&addr, ctx.machine.as_deref()))
            .await;
    }
    if let Some(closed_space) = closed.space {
        gc_workspace_meta(&client, ctx.machine.as_deref(), &[closed_space]).await;
    }
    CliOutcome::Silent
}
