use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

use super::{
    CliContext, CtlNotificationSound, CtlReadFormat, CtlReadSnapshot, CtlReadSource, CtlRequest,
    CtlResponse, CtlToastPosition, PaneInput, ViewMutation, ViewSnapshot, err, keys,
};
use crate::app::{App, Msg};
use crate::panes::Link;

static INSTANCE_SEQ: AtomicU64 = AtomicU64::new(0);
static ACTIVE_SEQ: AtomicU64 = AtomicU64::new(1);
const CALL_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_REQUEST_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ActivePointer {
    pid: u32,
    socket: String,
    updated_ms: u64,
}

#[derive(Debug)]
pub struct CtlHandle {
    socket: PathBuf,
    active: Option<PathBuf>,
    shutdown: Option<oneshot::Sender<()>>,
}

impl CtlHandle {
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    pub fn refresh_active(&self) {
        if let Some(active) = &self.active {
            let _ = write_active(active, &self.socket);
        }
    }
}

impl Drop for CtlHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        let _ = std::fs::remove_file(&self.socket);
        if let Some(active) = &self.active
            && let Ok(bytes) = std::fs::read(active)
            && let Ok(ptr) = serde_json::from_slice::<ActivePointer>(&bytes)
            && ptr.socket == self.socket.display().to_string()
        {
            let _ = std::fs::remove_file(active);
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let perms = std::fs::Permissions::from_mode(0o700);
    let _ = std::fs::set_permissions(dir, perms);
    Ok(())
}

fn write_active(active_path: &Path, socket_path: &Path) -> std::io::Result<()> {
    if let Some(dir) = active_path.parent() {
        ensure_private_dir(dir)?;
    }
    let ptr = ActivePointer {
        pid: std::process::id(),
        socket: socket_path.display().to_string(),
        updated_ms: now_ms(),
    };
    let seq = ACTIVE_SEQ.fetch_add(1, Ordering::Relaxed);
    let temp = active_path.with_file_name(format!("active.{}.{seq}.tmp", std::process::id()));
    std::fs::write(&temp, serde_json::to_vec(&ptr)?)?;
    if let Err(error) = std::fs::rename(&temp, active_path) {
        let _ = std::fs::remove_file(&temp);
        return Err(error);
    }
    Ok(())
}

pub fn start_server(app: &mut App, tx: UnboundedSender<Msg>) -> std::io::Result<()> {
    let session = super::resolve_session(None, |k| {
        app.env.get(k).map(|v| v.to_string_lossy().into_owned())
    });
    let paths = config::Paths::from_lookup(|k| app.env.get(k).map(ToOwned::to_owned));
    let explicit =
        config::Paths::ctl_socket_override_from(|k| app.env.get(k).map(ToOwned::to_owned));
    let (socket, active) = if let Some(sock) = explicit {
        (sock, None)
    } else {
        let instance = INSTANCE_SEQ.fetch_add(1, Ordering::Relaxed);
        (
            paths.ctl_socket(&session, std::process::id(), instance),
            Some(paths.ctl_active(&session)),
        )
    };
    if let Some(dir) = socket.parent() {
        ensure_private_dir(dir)?;
    }
    let _ = std::fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket)?;
    let _ = std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600));
    if let Some(active_path) = &active {
        let _ = write_active(active_path, &socket);
    }
    let (shutdown_tx, mut shutdown_rx) = oneshot::channel();
    app.ctl = Some(CtlHandle {
        socket: socket.clone(),
        active,
        shutdown: Some(shutdown_tx),
    });
    tokio::task::spawn_local(async move {
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => break,
                accepted = listener.accept() => {
                    let Ok((stream, _)) = accepted else {
                        break;
                    };
                    let tx = tx.clone();
                    tokio::task::spawn_local(async move {
                        let _ = serve_conn(stream, tx).await;
                    });
                }
            }
        }
    });
    Ok(())
}

async fn serve_conn(stream: UnixStream, tx: UnboundedSender<Msg>) -> std::io::Result<()> {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half.take(MAX_REQUEST_BYTES + 1));
    let mut line = String::new();
    let read_res = tokio::time::timeout(CALL_TIMEOUT, reader.read_line(&mut line)).await;
    let Ok(Ok(n)) = read_res else {
        return Ok(());
    };
    if n == 0 {
        return Ok(());
    }
    if line.len() as u64 > MAX_REQUEST_BYTES {
        let resp = CtlResponse::Error {
            code: err::INVALID_ARGUMENT.to_owned(),
            message: "ctl request exceeds size limit".to_owned(),
        };
        let mut encoded = serde_json::to_vec(&resp)?;
        encoded.push(b'\n');
        write_half.write_all(&encoded).await?;
        return write_half.flush().await;
    }
    let response = match serde_json::from_str::<CtlRequest>(line.trim()) {
        Ok(request) => {
            let (reply_tx, reply_rx) = oneshot::channel();
            let sent = tx.send(Msg::Apply {
                generation: None,
                apply: Box::new(move |app: &mut App| {
                    let resp = handle_request(app, request);
                    let _ = reply_tx.send(resp);
                }),
            });
            if sent.is_err() {
                CtlResponse::Error {
                    code: err::HC_ERROR.to_owned(),
                    message: "rodeo UI is shutting down".to_owned(),
                }
            } else {
                reply_rx.await.unwrap_or_else(|_| CtlResponse::Error {
                    code: err::HC_ERROR.to_owned(),
                    message: "rodeo UI dropped ctl request".to_owned(),
                })
            }
        }
        Err(error) => CtlResponse::Error {
            code: err::INVALID_ARGUMENT.to_owned(),
            message: format!("invalid ctl request: {error}"),
        },
    };
    let mut encoded = serde_json::to_vec(&response)?;
    encoded.push(b'\n');
    write_half.write_all(&encoded).await?;
    write_half.flush().await
}

fn handle_request(app: &mut App, request: CtlRequest) -> CtlResponse {
    match request {
        CtlRequest::GetView => {
            let area = if app.regions.surface.width > 0 && app.regions.surface.height > 0 {
                app.regions.surface
            } else {
                app.screen
            };
            let mut zoomed: Vec<String> = app.view.zoomed.iter().cloned().collect();
            zoomed.sort();
            CtlResponse::View {
                view: ViewSnapshot {
                    space: app.view.space.clone(),
                    tabs: app.view.tabs.clone(),
                    focus: app.view.focus.clone(),
                    zoomed,
                    area_x: area.x,
                    area_y: area.y,
                    area_width: area.width,
                    area_height: area.height,
                    cell_width: app.host.cell_px.0.max(1),
                    cell_height: app.host.cell_px.1.max(1),
                },
            }
        }
        CtlRequest::ApplyView { mutation } => {
            apply_view_mutation(app, mutation);
            CtlResponse::Ok
        }
        CtlRequest::ReadPane {
            pane_id,
            source,
            lines,
            format,
        } => {
            let snapshot = app
                .machines
                .pane(&pane_id)
                .and_then(|p| p.address())
                .and_then(|addr| app.panes.get(&addr))
                .map(|pane| {
                    let snap = pane
                        .term
                        .read_snapshot(source.to_vt(), lines, format.to_vt());
                    CtlReadSnapshot {
                        text: snap.text,
                        truncated: snap.truncated,
                    }
                });
            CtlResponse::Read { snapshot }
        }
        CtlRequest::WritePane { pane_id, input } => {
            let written = write_pane_sync(app, &pane_id, input);
            CtlResponse::Written { written }
        }
        CtlRequest::SetWindowTitle { title } => {
            let (changed, reason) = app.set_window_title_override(title);
            if reason == "invalid" {
                CtlResponse::Error {
                    code: err::INVALID_ARGUMENT.to_owned(),
                    message: "window title is empty".to_owned(),
                }
            } else {
                CtlResponse::WindowTitle {
                    changed,
                    reason: reason.to_owned(),
                }
            }
        }
        CtlRequest::ShowNotification {
            title,
            body,
            position,
            sound,
        } => {
            let (shown, reason) = app.show_cli_notification(
                &title,
                body.as_deref(),
                position.map(CtlToastPosition::to_config),
                sound.to_config(),
            );
            CtlResponse::Notification {
                shown,
                reason: reason.to_owned(),
            }
        }
        CtlRequest::ReloadConfig => {
            let status = match app.reload_config_status() {
                config::ReloadStatus::Applied => "applied",
                config::ReloadStatus::Partial => "partial",
                config::ReloadStatus::Failed => "failed",
            };
            CtlResponse::ReloadConfig {
                status: status.to_owned(),
                diagnostics: app.diagnostics.clone(),
            }
        }
    }
}

fn apply_view_mutation(app: &mut App, mutation: ViewMutation) {
    match mutation {
        ViewMutation::FocusSpace { space_id } => {
            if app.machines.space(&space_id).is_some() {
                app.focus_space(&space_id);
            } else {
                app.view.space = Some(space_id);
                refresh_local_doc(app);
            }
        }
        ViewMutation::FocusTab { space_id, tab_id } => {
            if app.machines.tab(&tab_id).is_some() {
                app.focus_tab(&tab_id);
            } else {
                if !space_id.is_empty() {
                    app.view.space = Some(space_id.clone());
                    app.view.tabs.insert(space_id, tab_id);
                }
                refresh_local_doc(app);
            }
        }
        ViewMutation::FocusPane {
            space_id,
            tab_id,
            pane_id,
        } => {
            if app.machines.pane(&pane_id).is_some() {
                app.focus_pane(&pane_id);
            } else {
                // Pane was likely just written by CLI; mirror known focus context immediately and reuse want_focus.
                app.view.want_focus = Some(pane_id.clone());
                if !space_id.is_empty() {
                    app.view.space = Some(space_id.clone());
                    if !tab_id.is_empty() {
                        app.view.tabs.insert(space_id, tab_id.clone());
                    }
                }
                if !tab_id.is_empty() {
                    app.view.focus.insert(tab_id, pane_id);
                }
                refresh_local_doc(app);
            }
        }
        ViewMutation::SetZoom { tab_id, zoomed } => {
            if zoomed {
                app.view.zoomed.insert(tab_id);
            } else {
                app.view.zoomed.remove(&tab_id);
            }
            app.view.reveal_tab = true;
            app.relayout();
        }
    }
    app.dirty = true;
}

fn refresh_local_doc(app: &mut App) {
    if let Some(local) = app.machines.get_mut(None) {
        local.slot.refresh();
    }
    app.pump(None);
}

fn write_pane_sync(app: &mut App, pane_id: &str, input: PaneInput) -> bool {
    let Some(address) = app.machines.pane(pane_id).and_then(|p| p.address()) else {
        return false;
    };
    let Some(pane) = app.panes.get_mut(&address) else {
        return false;
    };
    if pane.link != Link::Attached {
        return false;
    }
    let Some(writer) = pane.writer.as_ref() else {
        return false;
    };
    let bytes = match input {
        PaneInput::RawText { text } => text.into_bytes(),
        PaneInput::Keys { keys: key_specs } => {
            let Ok(events) = keys::parse_keys(&key_specs) else {
                return false;
            };
            let mut out = Vec::new();
            for event in &events {
                out.extend_from_slice(&pane.term.key(event));
            }
            out
        }
        PaneInput::Paste { text, submit_enter } => {
            let mut out = pane.term.paste(&text);
            if submit_enter {
                out.extend_from_slice(&pane.term.key(&crossterm::event::KeyEvent::new(
                    crossterm::event::KeyCode::Enter,
                    crossterm::event::KeyModifiers::NONE,
                )));
            }
            out
        }
    };
    if bytes.is_empty() {
        return true;
    }
    writer.input(bytes).is_ok()
}

#[derive(Debug, Clone)]
pub struct CtlClient {
    socket: PathBuf,
}

impl CtlClient {
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    pub async fn connect(ctx: &CliContext) -> Option<Self> {
        if ctx.machine.is_some() {
            return None;
        }
        if let Some(explicit) = ctx.env_var(config::CTL_SOCKET_ENV) {
            let path = PathBuf::from(explicit);
            if probe_socket(&path).await {
                return Some(Self { socket: path });
            }
        }
        let active_path = ctx.paths.ctl_active(&ctx.session);
        if let Ok(bytes) = std::fs::read(&active_path)
            && let Ok(ptr) = serde_json::from_slice::<ActivePointer>(&bytes)
        {
            let sock = PathBuf::from(&ptr.socket);
            if probe_socket(&sock).await {
                return Some(Self { socket: sock });
            }
            let _ = std::fs::remove_file(&sock);
            if let Ok(latest) = std::fs::read(&active_path)
                && let Ok(latest_ptr) = serde_json::from_slice::<ActivePointer>(&latest)
                && latest_ptr.socket == ptr.socket
            {
                let _ = std::fs::remove_file(&active_path);
            }
        }
        let dir = ctx.paths.ctl_dir(&ctx.session);
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return None;
        };
        let mut candidates: Vec<(SystemTime, PathBuf)> = entries
            .flatten()
            .filter_map(|e| {
                let path = e.path();
                (path.extension().and_then(|s| s.to_str()) == Some("sock")).then(|| {
                    let modified = e
                        .metadata()
                        .and_then(|m| m.modified())
                        .unwrap_or(UNIX_EPOCH);
                    (modified, path)
                })
            })
            .collect();
        candidates.sort_by_key(|a| std::cmp::Reverse(a.0));
        for (_, path) in candidates {
            if probe_socket(&path).await {
                return Some(Self { socket: path });
            }
            let _ = std::fs::remove_file(&path);
        }
        None
    }

    pub async fn connect_all(ctx: &CliContext) -> Vec<Self> {
        if ctx.machine.is_some() {
            return Vec::new();
        }
        let mut seen = std::collections::HashSet::new();
        let mut live = Vec::new();
        if let Some(explicit) = ctx.env_var(config::CTL_SOCKET_ENV) {
            let path = PathBuf::from(explicit);
            let key = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if probe_socket(&path).await && seen.insert(key) {
                live.push(Self { socket: path });
            }
        }
        let dir = ctx.paths.ctl_dir(&ctx.session);
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return live;
        };
        let mut candidates: Vec<(SystemTime, PathBuf)> = entries
            .flatten()
            .filter_map(|e| {
                let path = e.path();
                (path.extension().and_then(|s| s.to_str()) == Some("sock")).then(|| {
                    let modified = e
                        .metadata()
                        .and_then(|m| m.modified())
                        .unwrap_or(UNIX_EPOCH);
                    (modified, path)
                })
            })
            .collect();
        candidates.sort_by_key(|a| std::cmp::Reverse(a.0));
        for (_, path) in candidates {
            let key = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if seen.contains(&key) {
                continue;
            }
            if probe_socket(&path).await {
                seen.insert(key);
                live.push(Self { socket: path });
            } else {
                let _ = std::fs::remove_file(&path);
            }
        }
        live
    }

    pub async fn call(&self, request: &CtlRequest) -> Result<CtlResponse, String> {
        let mut stream = tokio::time::timeout(CALL_TIMEOUT, UnixStream::connect(&self.socket))
            .await
            .map_err(|_| "ctl connect timed out".to_owned())?
            .map_err(|e| format!("ctl connect failed: {e}"))?;
        let mut payload = serde_json::to_vec(request).map_err(|e| e.to_string())?;
        payload.push(b'\n');
        tokio::time::timeout(CALL_TIMEOUT, async {
            stream.write_all(&payload).await?;
            stream.flush().await?;
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            reader.read_line(&mut line).await?;
            Ok::<_, std::io::Error>(line)
        })
        .await
        .map_err(|_| "ctl request timed out".to_owned())?
        .map_err(|e| format!("ctl io failed: {e}"))
        .and_then(|line| {
            serde_json::from_str::<CtlResponse>(line.trim())
                .map_err(|e| format!("invalid ctl response: {e}"))
        })
    }

    pub async fn get_view(&self) -> Result<ViewSnapshot, String> {
        match self.call(&CtlRequest::GetView).await? {
            CtlResponse::View { view } => Ok(view),
            CtlResponse::Error { message, .. } => Err(message),
            other => Err(format!("unexpected ctl response: {other:?}")),
        }
    }

    pub async fn apply_view(&self, mutation: ViewMutation) -> Result<(), String> {
        match self.call(&CtlRequest::ApplyView { mutation }).await? {
            CtlResponse::Ok => Ok(()),
            CtlResponse::Error { message, .. } => Err(message),
            other => Err(format!("unexpected ctl response: {other:?}")),
        }
    }

    pub async fn read_pane(
        &self,
        pane_id: &str,
        source: CtlReadSource,
        lines: Option<usize>,
        format: CtlReadFormat,
    ) -> Result<Option<CtlReadSnapshot>, String> {
        match self
            .call(&CtlRequest::ReadPane {
                pane_id: pane_id.to_owned(),
                source,
                lines,
                format,
            })
            .await?
        {
            CtlResponse::Read { snapshot } => Ok(snapshot),
            CtlResponse::Error { message, .. } => Err(message),
            other => Err(format!("unexpected ctl response: {other:?}")),
        }
    }

    pub async fn write_pane(&self, pane_id: &str, input: PaneInput) -> Result<bool, String> {
        match self
            .call(&CtlRequest::WritePane {
                pane_id: pane_id.to_owned(),
                input,
            })
            .await?
        {
            CtlResponse::Written { written } => Ok(written),
            CtlResponse::Error { message, .. } => Err(message),
            other => Err(format!("unexpected ctl response: {other:?}")),
        }
    }

    pub async fn set_window_title(&self, title: Option<String>) -> Result<(bool, String), String> {
        match self.call(&CtlRequest::SetWindowTitle { title }).await? {
            CtlResponse::WindowTitle { changed, reason } => Ok((changed, reason)),
            CtlResponse::Error { message, .. } => Err(message),
            other => Err(format!("unexpected ctl response: {other:?}")),
        }
    }

    pub async fn show_notification(
        &self,
        title: String,
        body: Option<String>,
        position: Option<CtlToastPosition>,
        sound: CtlNotificationSound,
    ) -> Result<(bool, String), String> {
        match self
            .call(&CtlRequest::ShowNotification {
                title,
                body,
                position,
                sound,
            })
            .await?
        {
            CtlResponse::Notification { shown, reason } => Ok((shown, reason)),
            CtlResponse::Error { message, .. } => Err(message),
            other => Err(format!("unexpected ctl response: {other:?}")),
        }
    }

    pub async fn reload_config(&self) -> Result<(String, Vec<String>), String> {
        match self.call(&CtlRequest::ReloadConfig).await? {
            CtlResponse::ReloadConfig {
                status,
                diagnostics,
            } => Ok((status, diagnostics)),
            CtlResponse::Error { message, .. } => Err(message),
            other => Err(format!("unexpected ctl response: {other:?}")),
        }
    }
}

async fn probe_socket(path: &Path) -> bool {
    if !path.exists() {
        return false;
    }
    UnixStream::connect(path).await.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn connect_cleans_dead_active_pointer_and_falls_back_by_mtime() {
        let dir = std::env::temp_dir().join(format!("rodeo-ctl-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut env = hc::Env::new();
        env.set("HOME", &dir);
        env.set("XDG_RUNTIME_DIR", &dir);
        env.set("UID", "501");
        let paths = config::Paths::from_lookup(|k| env.get(k).map(ToOwned::to_owned));
        let session = format!("ctlsess-{}", std::process::id());
        let ctl_dir = paths.ctl_dir(&session);
        let _ = std::fs::remove_dir_all(&ctl_dir);
        std::fs::create_dir_all(&ctl_dir).unwrap();
        let dead = ctl_dir.join("111.sock");
        std::fs::write(&dead, b"").unwrap();
        write_active(&paths.ctl_active(&session), &dead).unwrap();

        let live_sock = ctl_dir.join("222.sock");
        let listener = UnixListener::bind(&live_sock).unwrap();

        let ctx = CliContext {
            session: session.clone(),
            machine: None,
            env,
            paths,
            config: config::Config::default(),
        };
        let found = CtlClient::connect(&ctx).await.expect("fallback socket");
        assert_eq!(found.socket(), live_sock);
        assert!(!dead.exists(), "dead socket should be cleaned");
        drop(listener);
        let _ = std::fs::remove_dir_all(&ctl_dir);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn stale_env_ctl_socket_falls_back_to_live_active_socket() {
        let dir = std::env::temp_dir().join(format!("rodeo-ctl-stale-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let stale_env_sock = dir.join("gone.sock");
        let mut env = hc::Env::new();
        env.set("HOME", &dir);
        env.set("XDG_RUNTIME_DIR", &dir);
        env.set("UID", "501");
        env.set(config::CTL_SOCKET_ENV, &stale_env_sock);
        let paths = config::Paths::from_lookup(|k| env.get(k).map(ToOwned::to_owned));
        let session = format!("ctlstale-{}", std::process::id());
        let ctl_dir = paths.ctl_dir(&session);
        let _ = std::fs::remove_dir_all(&ctl_dir);
        std::fs::create_dir_all(&ctl_dir).unwrap();

        let live_sock = ctl_dir.join("999.sock");
        let listener = UnixListener::bind(&live_sock).unwrap();
        write_active(&paths.ctl_active(&session), &live_sock).unwrap();

        let ctx = CliContext {
            session: session.clone(),
            machine: None,
            env,
            paths,
            config: config::Config::default(),
        };
        let found = CtlClient::connect(&ctx).await.expect("fallback socket");
        assert_eq!(found.socket(), live_sock);
        drop(listener);
        let _ = std::fs::remove_dir_all(&ctl_dir);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn connect_all_returns_live_sockets_and_cleans_dead_ones() {
        let dir = std::env::temp_dir().join(format!("rodeo-ctl-all-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut env = hc::Env::new();
        env.set("HOME", &dir);
        env.set("XDG_RUNTIME_DIR", &dir);
        env.set("UID", "501");
        let paths = config::Paths::from_lookup(|k| env.get(k).map(ToOwned::to_owned));
        let session = format!("ctlall-{}", std::process::id());
        let ctl_dir = paths.ctl_dir(&session);
        let _ = std::fs::remove_dir_all(&ctl_dir);
        std::fs::create_dir_all(&ctl_dir).unwrap();

        let dead = ctl_dir.join("111.sock");
        std::fs::write(&dead, b"").unwrap();
        let live1 = ctl_dir.join("222.sock");
        let live2 = ctl_dir.join("333.sock");
        let _l1 = UnixListener::bind(&live1).unwrap();
        let _l2 = UnixListener::bind(&live2).unwrap();
        env.set(config::CTL_SOCKET_ENV, &live1);

        let ctx = CliContext {
            session,
            machine: None,
            env,
            paths,
            config: config::Config::default(),
        };
        let found = CtlClient::connect_all(&ctx).await;
        assert_eq!(found.len(), 2);
        let found_paths: std::collections::HashSet<_> = found
            .into_iter()
            .map(|c| c.socket().to_path_buf())
            .collect();
        assert!(found_paths.contains(&live1));
        assert!(found_paths.contains(&live2));
        assert!(!dead.exists(), "dead socket should be cleaned");
        let _ = std::fs::remove_dir_all(&ctl_dir);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
