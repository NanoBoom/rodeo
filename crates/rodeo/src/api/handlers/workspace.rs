use doc::{Document, Node, Tab};
use serde_json::json;

use crate::api::backend::ViewBackend;
use crate::api::hc_ops::{
    ApiErr, SpawnPaneSpec, WorkspaceBuildCtx, build_pane_info, build_tab_info,
    build_workspace_info, canonical_id, connect_hc, detect_all_workspace_worktrees,
    detect_workspace_worktree, doc_edit_cas, find_workspace_group_members, fresh_ids,
    gc_workspace_meta, hc_address, load_doc, load_doc_terminals, load_meta, load_space_terminals,
    load_spaces_first_terminals, load_terminal_map, meta_edit_cas, needs_live_cwd, resolve_new_cwd,
    spawn_pane_terminal, view_focused_pane,
};
use crate::api::metadata::{self, now_ms};
use crate::api::{ArgCursor, ArgItem, CliContext, CliOutcome, ViewMutation, err};
use crate::terminal_env;

const HELP: &str = "usage:
  rodeo workspace list
  rodeo workspace create [--cwd PATH] [--label TEXT] [--env KEY=VALUE]... [--focus] [--no-focus]
  rodeo workspace get <workspace_id>
  rodeo workspace focus <workspace_id>
  rodeo workspace rename <workspace_id> <label>
  rodeo workspace report-metadata <workspace_id> --source ID [--token NAME=VALUE]... [--clear-token NAME]... [--seq N] [--ttl-ms N]
  rodeo workspace close <workspace_id> [--group]";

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
        "report-metadata" => report_metadata(ctx, rest).await,
        "close" => close(ctx, rest).await,
        other => CliOutcome::UsageError(format!("unknown workspace subcommand: {other}\n\n{HELP}")),
    }
}

async fn list(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:workspace:list";
    if rest
        .first()
        .is_some_and(|a| matches!(a.as_str(), "-h" | "--help"))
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
    let backend = ViewBackend::connect(ctx).await;
    let (doc_res, meta_res, view) = tokio::join!(
        load_doc(&client, ctx.machine.as_deref()),
        load_meta(&client, ctx.machine.as_deref()),
        backend.get_view()
    );
    let ((doc, _), (meta, _)) = match (doc_res, meta_res) {
        (Ok(d), Ok(m)) => (d, m),
        (Err(e), _) | (_, Err(e)) => {
            return e.into_outcome(id);
        }
    };
    let terminals = load_doc_terminals(&client, ctx.machine.as_deref(), &doc).await;
    let worktrees =
        detect_all_workspace_worktrees(&client, ctx.machine.as_deref(), &doc, &terminals).await;
    let home = ctx.env_var("HOME").unwrap_or_default();
    let bctx = WorkspaceBuildCtx {
        doc: &doc,
        terminals: &terminals,
        meta: &meta,
        view: &view,
        home: &home,
        now_ms: now_ms(),
    };
    let workspaces: Vec<_> = doc
        .spaces
        .iter()
        .enumerate()
        .map(|(i, sp)| build_workspace_info(&bctx, sp, i + 1, worktrees.get(&sp.id).cloned()))
        .collect();
    CliOutcome::ok_json(
        id,
        json!({ "type": "workspace_list", "workspaces": workspaces }),
    )
}

async fn create(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:workspace:create";
    let mut cwd = None;
    let mut label = String::new();
    let mut user_env = Vec::new();
    let mut focus = false;
    let mut cursor = ArgCursor::new(rest);
    while let Some(item) = cursor.next_item() {
        match item {
            ArgItem::Help => return CliOutcome::Help(HELP.to_owned()),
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
                    "unknown argument for workspace create: {name}\n\n{HELP}"
                ));
            }
            ArgItem::Positional(other) => {
                return CliOutcome::UsageError(format!(
                    "unknown argument for workspace create: {other}\n\n{HELP}"
                ));
            }
            ArgItem::Separator => {
                return CliOutcome::UsageError(format!(
                    "unexpected '--' for workspace create\n\n{HELP}"
                ));
            }
        }
    }

    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let backend = ViewBackend::connect(ctx).await;
    let (doc_res, view) = tokio::join!(
        load_doc(&client, ctx.machine.as_deref()),
        backend.get_view()
    );
    let (doc, _) = match doc_res {
        Ok(d) => d,
        Err(e) => return e.into_outcome(id),
    };
    let terminals = if needs_live_cwd(ctx, cwd) {
        let focused_addr = view_focused_pane(&doc, &view)
            .and_then(|pid| doc.pane(&pid)?.node.address().map(str::to_owned));
        load_terminal_map(&client, ctx.machine.as_deref(), focused_addr.as_deref()).await
    } else {
        std::collections::BTreeMap::new()
    };
    let resolved_cwd = resolve_new_cwd(ctx, &doc, &terminals, &view, cwd, None, None);
    let folder = resolved_cwd.clone().unwrap_or_default();
    let (ws_id, tab_id, pane_id) = fresh_ids(&doc);
    let spec = SpawnPaneSpec {
        workspace_id: &ws_id,
        tab_id: &tab_id,
        pane_id: &pane_id,
        cwd: resolved_cwd,
        user_env: &user_env,
        right_click: None,
        size: (view.area_width.max(2), view.area_height.max(1)),
    };
    let (ws_c, tab_c, pane_c, label_c, folder_c) = (
        ws_id.clone(),
        tab_id.clone(),
        pane_id.clone(),
        label.clone(),
        folder.clone(),
    );
    let (updated_doc, new_doc_addr) = match spawn_pane_terminal(
        &client,
        &backend,
        ctx,
        &spec,
        move |doc: &mut Document, addr: &str| {
            doc.new_space(
                &ws_c,
                &label_c,
                &folder_c,
                Tab::new(&tab_c, "", Node::terminal(&pane_c, addr)),
            )
            .map_err(|e| ApiErr::new(err::HC_ERROR, e.to_string()))
        },
    )
    .await
    {
        Ok(res) => res,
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
    let (view, terminals, meta_res) = tokio::join!(
        backend.get_view(),
        load_terminal_map(&client, ctx.machine.as_deref(), Some(&new_doc_addr)),
        load_meta(&client, ctx.machine.as_deref())
    );
    let (meta, _) = meta_res.unwrap_or_default();
    let home = ctx.env_var("HOME").unwrap_or_default();
    let now = now_ms();
    let bctx = WorkspaceBuildCtx {
        doc: &updated_doc,
        terminals: &terminals,
        meta: &meta,
        view: &view,
        home: &home,
        now_ms: now,
    };
    let number = updated_doc
        .spaces
        .iter()
        .position(|s| s.id == ws_id)
        .map_or(1, |idx| idx + 1);
    let space = updated_doc.space(&ws_id).expect("created space exists");
    let tab = space.tab(&tab_id).expect("created tab exists");
    let wt_info =
        detect_workspace_worktree(&client, ctx.machine.as_deref(), space, &terminals).await;
    let ws_info = build_workspace_info(&bctx, space, number, wt_info);
    let tab_info = build_tab_info(&updated_doc, &terminals, &view, space, tab);
    let pane_info = build_pane_info(&updated_doc, &terminals, &view, &pane_id, now);
    CliOutcome::ok_json(
        id,
        json!({
            "type": "workspace_created",
            "workspace": ws_info,
            "tab": tab_info,
            "root_pane": pane_info,
        }),
    )
}

async fn get(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:workspace:get";
    if rest
        .first()
        .is_some_and(|a| matches!(a.as_str(), "-h" | "--help"))
    {
        return CliOutcome::Help(HELP.to_owned());
    }
    if rest.len() != 1 {
        return CliOutcome::UsageError(format!("workspace get requires <workspace_id>\n\n{HELP}"));
    }
    let ws_id = match canonical_id(&rest[0], ctx.machine.as_deref()) {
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
    let Some((idx, space)) = doc.spaces.iter().enumerate().find(|(_, s)| s.id == ws_id) else {
        return ApiErr::new(
            err::WORKSPACE_NOT_FOUND,
            format!("workspace '{ws_id}' not found"),
        )
        .into_outcome(id);
    };
    let (meta_res, terminals, view) = tokio::join!(
        load_meta(&client, ctx.machine.as_deref()),
        load_space_terminals(&client, ctx.machine.as_deref(), space),
        backend.get_view()
    );
    let (meta, _) = meta_res.unwrap_or_default();
    let wt_info =
        detect_workspace_worktree(&client, ctx.machine.as_deref(), space, &terminals).await;
    let home = ctx.env_var("HOME").unwrap_or_default();
    let bctx = WorkspaceBuildCtx {
        doc: &doc,
        terminals: &terminals,
        meta: &meta,
        view: &view,
        home: &home,
        now_ms: now_ms(),
    };
    let info = build_workspace_info(&bctx, space, idx + 1, wt_info);
    CliOutcome::ok_json(id, json!({ "type": "workspace_info", "workspace": info }))
}

async fn focus(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:workspace:focus";
    if rest
        .first()
        .is_some_and(|a| matches!(a.as_str(), "-h" | "--help"))
    {
        return CliOutcome::Help(HELP.to_owned());
    }
    if rest.len() != 1 {
        return CliOutcome::UsageError(format!(
            "workspace focus requires <workspace_id>\n\n{HELP}"
        ));
    }
    let ws_id = match canonical_id(&rest[0], ctx.machine.as_deref()) {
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
    if doc.space(&ws_id).is_none() {
        return ApiErr::new(
            err::WORKSPACE_NOT_FOUND,
            format!("workspace '{ws_id}' not found"),
        )
        .into_outcome(id);
    }
    if let Err(e) = backend
        .apply_view(
            ViewMutation::FocusSpace {
                space_id: ws_id.clone(),
            },
            &doc,
        )
        .await
    {
        return ApiErr::new(err::HC_ERROR, e).into_outcome(id);
    }
    let (idx, space) = doc
        .spaces
        .iter()
        .enumerate()
        .find(|(_, s)| s.id == ws_id)
        .expect("workspace exists");
    let (view, meta_res, terminals) = tokio::join!(
        backend.get_view(),
        load_meta(&client, ctx.machine.as_deref()),
        load_space_terminals(&client, ctx.machine.as_deref(), space)
    );
    let (meta, _) = meta_res.unwrap_or_default();
    let home = ctx.env_var("HOME").unwrap_or_default();
    let bctx = WorkspaceBuildCtx {
        doc: &doc,
        terminals: &terminals,
        meta: &meta,
        view: &view,
        home: &home,
        now_ms: now_ms(),
    };
    let wt_info =
        detect_workspace_worktree(&client, ctx.machine.as_deref(), space, &terminals).await;
    let info = build_workspace_info(&bctx, space, idx + 1, wt_info);
    CliOutcome::ok_json(id, json!({ "type": "workspace_info", "workspace": info }))
}

async fn rename(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:workspace:rename";
    if rest
        .first()
        .is_some_and(|a| matches!(a.as_str(), "-h" | "--help"))
    {
        return CliOutcome::Help(HELP.to_owned());
    }
    if rest.len() < 2 {
        return CliOutcome::UsageError(format!(
            "workspace rename requires <workspace_id> <label>\n\n{HELP}"
        ));
    }
    let ws_id = match canonical_id(&rest[0], ctx.machine.as_deref()) {
        Ok(id) => id,
        Err(e) => return e.into_outcome(id),
    };
    let label = rest[1..].join(" ");
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let backend = ViewBackend::connect(ctx).await;
    let ws_c = ws_id.clone();
    let label_c = label.clone();
    let (doc, ()) = match doc_edit_cas(&client, ctx.machine.as_deref(), |doc| {
        doc.rename_space(&ws_c, &label_c).map_err(|_| {
            ApiErr::new(
                err::WORKSPACE_NOT_FOUND,
                format!("workspace '{ws_c}' not found"),
            )
        })
    })
    .await
    {
        Ok(r) => r,
        Err(e) => return e.into_outcome(id),
    };
    let (idx, space) = doc
        .spaces
        .iter()
        .enumerate()
        .find(|(_, s)| s.id == ws_id)
        .expect("workspace exists");
    let (meta_res, terminals, view) = tokio::join!(
        load_meta(&client, ctx.machine.as_deref()),
        load_space_terminals(&client, ctx.machine.as_deref(), space),
        backend.get_view()
    );
    let (meta, _) = meta_res.unwrap_or_default();
    let home = ctx.env_var("HOME").unwrap_or_default();
    let bctx = WorkspaceBuildCtx {
        doc: &doc,
        terminals: &terminals,
        meta: &meta,
        view: &view,
        home: &home,
        now_ms: now_ms(),
    };
    let wt_info =
        detect_workspace_worktree(&client, ctx.machine.as_deref(), space, &terminals).await;
    let info = build_workspace_info(&bctx, space, idx + 1, wt_info);
    CliOutcome::ok_json(id, json!({ "type": "workspace_info", "workspace": info }))
}

async fn report_metadata(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:workspace:report-metadata";
    if rest
        .first()
        .is_some_and(|a| matches!(a.as_str(), "-h" | "--help"))
    {
        return CliOutcome::Help(HELP.to_owned());
    }
    let Some((raw_ws, flags)) = rest.split_first() else {
        return CliOutcome::UsageError(format!(
            "workspace report-metadata requires <workspace_id> --source ID\n\n{HELP}"
        ));
    };
    let ws_id = match canonical_id(raw_ws, ctx.machine.as_deref()) {
        Ok(id) => id,
        Err(e) => return e.into_outcome(id),
    };
    let mut source = None;
    let mut tokens = Vec::new();
    let mut seq = None;
    let mut ttl_ms = None;
    let mut cursor = ArgCursor::new(flags);
    while let Some(item) = cursor.next_item() {
        match item {
            ArgItem::Help => return CliOutcome::Help(HELP.to_owned()),
            ArgItem::Flag {
                name: "--source",
                inline,
            } => match cursor.take_value("--source", inline) {
                Ok(val) => source = Some(val.to_owned()),
                Err(out) => return out,
            },
            ArgItem::Flag {
                name: "--token",
                inline,
            } => {
                let val = match cursor.take_value("--token", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                let Some((k, v)) = val.split_once('=') else {
                    return CliOutcome::UsageError(format!(
                        "invalid --token '{val}': expected NAME=VALUE"
                    ));
                };
                tokens.push((k.to_owned(), Some(v.to_owned())));
            }
            ArgItem::Flag {
                name: "--clear-token",
                inline,
            } => match cursor.take_value("--clear-token", inline) {
                Ok(val) => tokens.push((val.to_owned(), None)),
                Err(out) => return out,
            },
            ArgItem::Flag {
                name: "--seq",
                inline,
            } => {
                let val = match cursor.take_value("--seq", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                match val.parse::<u64>() {
                    Ok(n) => seq = Some(n),
                    Err(_) => return CliOutcome::UsageError(format!("invalid --seq '{val}'")),
                }
            }
            ArgItem::Flag {
                name: "--ttl-ms",
                inline,
            } => {
                let val = match cursor.take_value("--ttl-ms", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                match val.parse::<u64>() {
                    Ok(n) => ttl_ms = Some(n),
                    Err(_) => return CliOutcome::UsageError(format!("invalid --ttl-ms '{val}'")),
                }
            }
            ArgItem::Flag { name, .. } => {
                return CliOutcome::UsageError(format!(
                    "unknown argument for workspace report-metadata: {name}\n\n{HELP}"
                ));
            }
            ArgItem::Positional(other) => {
                return CliOutcome::UsageError(format!(
                    "unknown argument for workspace report-metadata: {other}\n\n{HELP}"
                ));
            }
            ArgItem::Separator => {
                return CliOutcome::UsageError(format!(
                    "unexpected '--' for workspace report-metadata\n\n{HELP}"
                ));
            }
        }
    }
    let Some(source) = source else {
        return CliOutcome::UsageError("--source is required".into());
    };
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let (doc, _) = match load_doc(&client, ctx.machine.as_deref()).await {
        Ok(d) => d,
        Err(e) => return e.into_outcome(id),
    };
    if doc.space(&ws_id).is_none() {
        return ApiErr::new(
            err::WORKSPACE_NOT_FOUND,
            format!("workspace '{ws_id}' not found"),
        )
        .into_outcome(id);
    }
    let now = now_ms();
    if let Err(e) = meta_edit_cas(&client, ctx.machine.as_deref(), |meta| {
        metadata::apply_workspace_meta_patch(meta, &ws_id, &source, &tokens, seq, ttl_ms, now)
            .map(|_| ())
            .map_err(|me| ApiErr::new(me.code, me.message))
    })
    .await
    {
        return e.into_outcome(id);
    }
    CliOutcome::Silent
}

async fn close(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:workspace:close";
    if rest
        .first()
        .is_some_and(|a| matches!(a.as_str(), "-h" | "--help"))
    {
        return CliOutcome::Help(HELP.to_owned());
    }
    let Some((raw_ws, flags)) = rest.split_first() else {
        return CliOutcome::UsageError(format!(
            "workspace close requires <workspace_id> [--group]\n\n{HELP}"
        ));
    };
    let ws_id = match canonical_id(raw_ws, ctx.machine.as_deref()) {
        Ok(id) => id,
        Err(e) => return e.into_outcome(id),
    };
    let mut group = false;
    let mut cursor = ArgCursor::new(flags);
    while let Some(item) = cursor.next_item() {
        match item {
            ArgItem::Help => return CliOutcome::Help(HELP.to_owned()),
            ArgItem::Flag {
                name: "--group",
                inline,
            } => {
                if let Err(out) = ArgCursor::expect_no_value("--group", inline) {
                    return out;
                }
                group = true;
            }
            ArgItem::Flag { name, .. } => {
                return CliOutcome::UsageError(format!(
                    "unknown argument for workspace close: {name}\n\n{HELP}"
                ));
            }
            ArgItem::Positional(flag) => {
                return CliOutcome::UsageError(format!(
                    "unknown argument for workspace close: {flag}\n\n{HELP}"
                ));
            }
            ArgItem::Separator => {
                return CliOutcome::UsageError(format!(
                    "unexpected '--' for workspace close\n\n{HELP}"
                ));
            }
        }
    }
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let (doc, _) = match load_doc(&client, ctx.machine.as_deref()).await {
        Ok(d) => d,
        Err(e) => return e.into_outcome(id),
    };
    if doc.space(&ws_id).is_none() {
        return ApiErr::new(
            err::WORKSPACE_NOT_FOUND,
            format!("workspace '{ws_id}' not found"),
        )
        .into_outcome(id);
    }
    let terminals = load_spaces_first_terminals(&client, ctx.machine.as_deref(), &doc).await;
    let targets = if let Some(members) =
        find_workspace_group_members(&client, &doc, &terminals, ctx.machine.as_deref(), &ws_id)
            .await
    {
        if !group {
            return ApiErr::new(
                err::WORKSPACE_GROUP_CLOSE_REQUIRED,
                format!(
                    "workspace '{ws_id}' has {} open linked worktree(s); pass --group to close the whole group",
                    members.len() - 1
                ),
            )
            .into_outcome(id);
        }
        members
    } else {
        vec![ws_id.clone()]
    };

    let targets_c = targets.clone();
    let (_, doomed_terminals) = match doc_edit_cas(&client, ctx.machine.as_deref(), |doc| {
        let mut doomed = Vec::new();
        for target in &targets_c {
            if let Ok(closed) = doc.close_space(target) {
                doomed.extend(closed.terminals);
            }
        }
        Ok(doomed)
    })
    .await
    {
        Ok(r) => r,
        Err(e) => return e.into_outcome(id),
    };
    for addr in doomed_terminals {
        let _ = client
            .kill(&hc_address(&addr, ctx.machine.as_deref()))
            .await;
    }
    gc_workspace_meta(&client, ctx.machine.as_deref(), &targets).await;
    CliOutcome::Silent
}
