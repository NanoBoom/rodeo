use config::Action;
use doc::{Axis, Document, Node, Size, Tab};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;
use rodeo::app::{App, HostInfo, Options};
use rodeo::view::{Mode, Nav};

fn doc() -> Document {
    let mut doc = Document::default();
    let mut tab = Tab::new("tb1", "", Node::terminal("pa", "t1"));
    tab.root
        .children_mut()
        .expect("a row")
        .push(Node::terminal("pb", "t2"));
    doc.new_space("sp1", "work", "/w", tab).expect("a space");
    doc.new_tab(
        "sp1",
        Tab::new("tb2", "logs", Node::terminal("pc", "t3")),
        None,
    )
    .expect("a tab");
    doc.new_space(
        "sp2",
        "other",
        "/o",
        Tab::new("tb3", "", Node::terminal("pd", "t4")),
    )
    .expect("a space");
    doc
}

fn app() -> App {
    app_with_config("[ui]\nconfirm_close = false\n")
}

fn new_app(toml: &str, tag: &str) -> App {
    let dir = std::env::temp_dir().join(format!("rodeo-actions-{tag}-{}", std::process::id()));
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut app = App::new(
        Options {
            env: hc::Env::new().with("HOME", "/home/me"),
            config_path: dir.join("config.toml"),
            prefs_path: dir.join("prefs.json"),
            loaded: config::Config::parse(toml, &dir),
            host: HostInfo {
                cell_px: (8, 16),
                ..HostInfo::default()
            },
            caller: None,
            notes: Vec::new(),
            hostname: "box".into(),
            launch_dir: None,
        },
        tx,
    );
    app.screen = Rect::new(0, 0, 120, 40);
    app
}

fn app_with_config(toml: &str) -> App {
    let mut app = new_app(toml, "local");
    let slot = &mut app.machines.iter_mut().next().expect("local").slot;
    assert!(slot.command().is_some());
    slot.read_done(Ok((doc().to_value(), 1)));
    app.after_docs();
    app
}

fn local_doc(app: &App) -> Document {
    app.machines.local().slot.doc().clone()
}

fn focused(app: &App) -> String {
    app.view
        .focused_pane(&app.machines)
        .expect("a focused pane")
}

#[test]
fn the_view_starts_on_the_first_space_tab_and_pane() {
    let app = app();
    assert_eq!(app.view.space.as_deref(), Some("sp1"));
    assert_eq!(app.view.active_tab(&app.machines).as_deref(), Some("tb1"));
    assert_eq!(focused(&app), "pa");
    assert_eq!(app.geoms["tb1"].panes.len(), 2);
}

#[test]
fn focus_moves_by_direction_cycle_and_last() {
    let mut app = app();
    app.run_action(Action::FocusPaneRight);
    assert_eq!(focused(&app), "pb");
    app.run_action(Action::FocusPaneRight);
    assert_eq!(focused(&app), "pb", "no pane further right");
    app.run_action(Action::CyclePaneNext);
    assert_eq!(focused(&app), "pa");
    app.run_action(Action::LastPane);
    assert_eq!(focused(&app), "pb");
}

#[test]
fn swaps_zoom_and_resizes_change_the_doc_or_view() {
    let mut app = app();
    app.run_action(Action::SwapPaneRight);
    let order: Vec<String> = local_doc(&app).spaces[0].tabs[0]
        .panes()
        .iter()
        .map(|p| p.id.clone())
        .collect();
    assert_eq!(order, ["pb", "pa"]);
    assert_eq!(focused(&app), "pa", "focus follows the moved pane");
    app.run_action(Action::Zoom);
    assert!(app.view.is_zoomed("tb1"));
    assert_eq!(app.geoms["tb1"].panes.len(), 1);
    app.run_action(Action::Zoom);
    app.run_action(Action::ResizePaneLeft);
    let sizes: Vec<Option<Size>> = local_doc(&app).spaces[0].tabs[0]
        .root
        .children()
        .iter()
        .map(|c| c.size)
        .collect();
    assert!(
        matches!(sizes[1], Some(Size::Weight { weight }) if weight > 1.0),
        "{sizes:?}"
    );
}

#[test]
fn tabs_and_spaces_switch_move_and_rename() {
    let mut app = app();
    app.run_action(Action::NextTab);
    assert_eq!(app.view.active_tab(&app.machines).as_deref(), Some("tb2"));
    app.run_action(Action::SwitchTab(0));
    assert_eq!(app.view.active_tab(&app.machines).as_deref(), Some("tb1"));
    app.run_action(Action::MoveTabNext);
    let tabs: Vec<String> = local_doc(&app).spaces[0]
        .tabs
        .iter()
        .map(|t| t.id.clone())
        .collect();
    assert_eq!(tabs, ["tb2", "tb1"]);
    app.run_action(Action::NextWorkspace);
    assert_eq!(app.view.space.as_deref(), Some("sp2"));
    app.run_action(Action::SwitchWorkspace(0));
    assert_eq!(app.view.space.as_deref(), Some("sp1"));
    assert_eq!(
        app.view.active_tab(&app.machines).as_deref(),
        Some("tb1"),
        "each space keeps its tab"
    );
    app.finish_rename(
        rodeo::overlay::RenameTarget::Tab {
            tab: "tb1".into(),
            original: "2".into(),
            custom: false,
        },
        "main".into(),
    );
    assert_eq!(local_doc(&app).spaces[0].tabs[1].name, "main");
}

#[test]
fn modes_and_the_sidebar_toggle() {
    let mut app = app();
    app.conn.state = rodeo::app::ConnState::Online;
    app.run_action(Action::WorkspacePicker);
    assert_eq!(app.view.mode, Mode::Navigate);
    app.run_action(Action::NavigateWorkspaceDown);
    assert_eq!(app.view.nav.as_ref().and_then(Nav::space), Some("sp2"));
    app.run_action(Action::NavigateWorkspaceDown);
    assert_eq!(
        app.view.nav.as_ref().and_then(Nav::space),
        Some("sp1"),
        "the desktop list wraps"
    );
    app.leave_mode();
    app.run_action(Action::ResizeMode);
    assert_eq!(app.view.mode, Mode::Resize);
    app.leave_mode();
    let before = app.regions.sidebar.width;
    app.run_action(Action::ToggleSidebar);
    assert_eq!(app.prefs.sidebar_collapsed, Some(true));
    assert!(app.regions.sidebar.width < before);
}

#[test]
fn closing_without_confirm_edits_the_doc() {
    let mut app = app();
    app.run_action(Action::ClosePane);
    assert_eq!(local_doc(&app).spaces[0].tabs[0].panes().len(), 1);
    assert_eq!(focused(&app), "pb");
    app.run_action(Action::CloseTab);
    assert_eq!(local_doc(&app).spaces[0].tabs.len(), 1);
    app.run_action(Action::CloseWorkspace);
    assert_eq!(local_doc(&app).spaces.len(), 1);
    assert_eq!(app.view.space.as_deref(), Some("sp2"));
}

#[test]
fn hits_match_the_drawn_frame() {
    let mut app = app();
    app.conn.state = rodeo::app::ConnState::Online;
    let mut terminal = Terminal::new(TestBackend::new(120, 40)).expect("a terminal");
    terminal
        .draw(|frame| rodeo::render::draw(&mut app, frame))
        .expect("a frame");
    let hits = &app.hits;
    assert_eq!(hits.panes.len(), 2);
    let left = hits.panes[0].clone();
    assert_eq!(
        hits.pane_at(left.rect.x + 2, left.rect.y + 2)
            .map(|p| p.key.as_str()),
        Some("pa")
    );
    let split = hits.splits[0].clone();
    assert_eq!(split.axis, Axis::Row);
    assert_eq!(
        hits.split_at(split.pos, split.hit.y + 1).map(|s| s.index),
        Some(0)
    );
    let (tab, key) = hits.tabs.tabs[1].clone();
    assert_eq!(key, "tb2");
    assert_eq!(hits.tab_at(tab.x, tab.y), Some("tb2"));
    assert!(hits.tabs.new_tab.is_some());
    assert_eq!(hits.sidebar.spaces.len(), 2);
    assert!(hits.sidebar.toggle.is_some());
    assert_eq!(hits.sidebar.divider.map(|d| d.x), Some(25));
    let buffer = terminal.backend().buffer();
    let row: String = (0..120)
        .map(|x| buffer[(x, 0)].symbol().to_owned())
        .collect();
    assert!(row.starts_with(" rodeo▍"), "{row}");
    assert!(row.contains("logs"), "{row}");
}

#[test]
fn pane_nav_wrap_and_unzoom_follow_config() {
    let mut stop_app = app();
    stop_app.run_action(Action::FocusPaneLeft);
    assert_eq!(focused(&stop_app), "pa", "default stop does not wrap");

    let mut wrap_app = app_with_config(
        "[ui]\nconfirm_close = false\n[keys]\npane_nav_at_edge = \"wrap\"\npane_nav_unzoom = true\n",
    );
    wrap_app.run_action(Action::FocusPaneLeft);
    assert_eq!(
        focused(&wrap_app),
        "pb",
        "wrap moves from left edge to right"
    );
    wrap_app.run_action(Action::FocusPaneRight);
    assert_eq!(
        focused(&wrap_app),
        "pa",
        "wrap moves from right edge to left"
    );

    wrap_app.run_action(Action::Zoom);
    assert!(wrap_app.view.is_zoomed("tb1"));
    wrap_app.run_action(Action::FocusPaneRight);
    assert!(!wrap_app.view.is_zoomed("tb1"), "unzoom clears zoom on nav");
    assert_eq!(focused(&wrap_app), "pb");
}

#[test]
fn pane_nav_passthrough_forwards_only_direct_keys_for_matching_foreground() {
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use rodeo::app::Msg;

    let mut app = app_with_config(
        "[ui]\nconfirm_close = false\n[keys]\n\
         focus_pane_left = [\"prefix+h\", \"ctrl+h\"]\n\
         focus_pane_right = [\"prefix+l\", \"ctrl+l\"]\n\
         resize_pane_left = \"alt+shift+left\"\n\
         pane_nav_passthrough = [\"nvim\"]\n",
    );
    let term_with_fg = |address: &str, name: &str| hc::Terminal {
        address: address.to_owned(),
        state: "live".to_owned(),
        cols: 60,
        rows: 30,
        foreground: Some(hc::Foreground {
            pid: 42,
            name: name.to_owned(),
            argv: vec![format!("/opt/homebrew/bin/{name}")],
            cwd: "/w".to_owned(),
        }),
        ..hc::Terminal::default()
    };
    app.terminals = hc::Terminals::new(
        hc::Snapshot {
            seq: 1,
            terminals: vec![term_with_fg("t1", "nvim"), term_with_fg("t2", "zsh")],
        },
        &hc::Filter::default(),
    );
    app.sync_panes();

    // Direct focus key in matching foreground (nvim) passes through.
    app.handle(Msg::Host(Event::Key(KeyEvent::new(
        KeyCode::Char('l'),
        KeyModifiers::CONTROL,
    ))));
    assert_eq!(focused(&app), "pa");
    assert!(!app.panes.get("t1").expect("t1").queued().is_empty());

    // Direct resize key in matching foreground also passes through.
    let before_len = app.panes.get("t1").expect("t1").queued().len();
    app.handle(Msg::Host(Event::Key(KeyEvent::new(
        KeyCode::Left,
        KeyModifiers::ALT | KeyModifiers::SHIFT,
    ))));
    assert_eq!(focused(&app), "pa");
    assert!(app.panes.get("t1").expect("t1").queued().len() > before_len);

    // Prefixed key still moves focus even inside nvim.
    app.handle(Msg::Host(Event::Key(KeyEvent::new(
        KeyCode::Char('b'),
        KeyModifiers::CONTROL,
    ))));
    app.handle(Msg::Host(Event::Key(KeyEvent::new(
        KeyCode::Char('l'),
        KeyModifiers::NONE,
    ))));
    assert_eq!(focused(&app), "pb");

    // Non-matching foreground (zsh) handles direct key natively.
    app.handle(Msg::Host(Event::Key(KeyEvent::new(
        KeyCode::Char('h'),
        KeyModifiers::CONTROL,
    ))));
    assert_eq!(focused(&app), "pa");
    assert!(app.panes.get("t2").expect("t2").queued().is_empty());
}

fn remote_app_with_config(toml: &str) -> App {
    let mut app = new_app(toml, "remote");
    app.machines.update(vec![hc::MachineView {
        name: "cc2".into(),
        state: "connected".into(),
        temporary: false,
        ..hc::MachineView::default()
    }]);
    let mut rdoc = Document::default();
    let mut tab = Tab::new("tb1", "", Node::terminal("pa", "t1"));
    tab.root
        .children_mut()
        .expect("a row")
        .push(Node::terminal("pb", "t2"));
    rdoc.new_space("sp1", "remote", "/r", tab).expect("a space");
    let local_slot = &mut app.machines.get_mut(None).expect("local").slot;
    assert!(local_slot.command().is_some());
    local_slot.read_done(Ok((Document::default().to_value(), 1)));
    let remote_slot = &mut app.machines.get_mut(Some("cc2")).expect("cc2").slot;
    assert!(remote_slot.command().is_some());
    remote_slot.read_done(Ok((rdoc.to_value(), 1)));
    app.after_docs();
    app
}

fn term_with_fg(address: &str, name: &str) -> hc::Terminal {
    hc::Terminal {
        address: address.to_owned(),
        state: "live".to_owned(),
        cols: 60,
        rows: 30,
        foreground: Some(hc::Foreground {
            pid: 42,
            name: name.to_owned(),
            argv: vec![format!("/opt/homebrew/bin/{name}")],
            cwd: "/r".to_owned(),
        }),
        ..hc::Terminal::default()
    }
}

fn set_remote_terminals(app: &mut App, fg1: &str, fg2: &str) {
    app.terminals = hc::Terminals::new(
        hc::Snapshot {
            seq: 1,
            terminals: vec![term_with_fg("cc2/t1", fg1), term_with_fg("cc2/t2", fg2)],
        },
        &hc::Filter::default(),
    );
    app.sync_panes();
}

fn send_osc(app: &mut App, address: &str, seq: &[u8]) {
    app.handle(rodeo::app::Msg::Output {
        address: address.to_owned(),
        attach: 0,
        output: Some(hc::Output::Bytes(seq.to_vec().into())),
    });
}

fn remote_weight(app: &App, index: usize) -> f32 {
    let rdoc = app.machines.get(Some("cc2")).expect("cc2").slot.doc();
    match rdoc.spaces[0].tabs[0].root.children()[index].size {
        Some(Size::Weight { weight }) => weight,
        None => 1.0,
        other => panic!("unexpected size: {other:?}"),
    }
}

#[test]
fn osc_7578_controls_remote_pane_focus_wrap_unzoom_and_resize() {
    let mut app = remote_app_with_config(
        "[ui]\nconfirm_close = false\n[keys]\n\
         pane_nav_at_edge = \"wrap\"\n\
         pane_nav_unzoom = true\n\
         pane_nav_passthrough = [\"nvim\"]\n",
    );
    set_remote_terminals(&mut app, "nvim", "nvim");
    assert_eq!(focused(&app), "cc2/pa");

    // Focus right moves to cc2/pb; focus right again wraps to cc2/pa.
    send_osc(&mut app, "cc2/t1", b"\x1b]7578;rodeo;focus;right\x07");
    assert_eq!(focused(&app), "cc2/pb");
    send_osc(&mut app, "cc2/t2", b"\x1b]7578;rodeo;focus;right\x1b\\");
    assert_eq!(focused(&app), "cc2/pa");

    // Explicit unzoom clears zoom without changing focus.
    app.run_action(Action::Zoom);
    assert!(app.view.is_zoomed("cc2/tb1"));
    send_osc(&mut app, "cc2/t1", b"\x1b]7578;rodeo;unzoom\x07");
    assert!(!app.view.is_zoomed("cc2/tb1"));
    assert_eq!(focused(&app), "cc2/pa");

    // Focus with pane_nav_unzoom clears zoom and moves focus.
    app.run_action(Action::Zoom);
    assert!(app.view.is_zoomed("cc2/tb1"));
    send_osc(&mut app, "cc2/t1", b"\x1b]7578;rodeo;focus;right\x07");
    assert!(!app.view.is_zoomed("cc2/tb1"));
    assert_eq!(focused(&app), "cc2/pb");
    send_osc(&mut app, "cc2/t2", b"\x1b]7578;rodeo;focus;left\x07");
    assert_eq!(focused(&app), "cc2/pa");

    // Default resize step applies when amount is omitted.
    let w0 = remote_weight(&app, 0);
    send_osc(&mut app, "cc2/t1", b"\x1b]7578;rodeo;resize;right\x07");
    let w_default = remote_weight(&app, 0);
    let default_delta = w_default - w0;
    assert!(
        default_delta > 0.0,
        "expected growth, got {w0} -> {w_default}"
    );

    // Explicit small resize amount produces a smaller delta than default.
    send_osc(
        &mut app,
        "cc2/t1",
        b"\x1b]7578;rodeo;resize;right;0.0300\x07",
    );
    let w_small = remote_weight(&app, 0);
    let small_delta = w_small - w_default;
    assert!(small_delta > 0.0 && small_delta < default_delta);

    // Explicit larger resize amount produces a larger delta than default.
    send_osc(
        &mut app,
        "cc2/t1",
        b"\x1b]7578;rodeo;resize;left;0.1500\x1b\\",
    );
    let w_large = remote_weight(&app, 0);
    let large_delta = w_small - w_large;
    assert!(large_delta > default_delta);
}

#[test]
fn osc_7578_allows_recent_nav_passthrough_window() {
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use rodeo::app::Msg;

    let mut app = remote_app_with_config(
        "[ui]\nconfirm_close = false\n[keys]\n\
         focus_pane_right = [\"prefix+l\", \"ctrl+l\"]\n\
         pane_nav_passthrough = [\"nvim\"]\n",
    );
    set_remote_terminals(&mut app, "nvim", "zsh");

    // Direct passthrough key while foreground matches nvim records last_nav_passthrough.
    app.handle(Msg::Host(Event::Key(KeyEvent::new(
        KeyCode::Char('l'),
        KeyModifiers::CONTROL,
    ))));
    assert_eq!(focused(&app), "cc2/pa");
    assert!(!app.panes.get("cc2/t1").expect("cc2/t1").queued().is_empty());

    // Even if foreground switches to zsh, the 1s passthrough window permits OSC nav.
    set_remote_terminals(&mut app, "zsh", "zsh");
    send_osc(&mut app, "cc2/t1", b"\x1b]7578;rodeo;focus;right\x07");
    assert_eq!(focused(&app), "cc2/pb");
}

#[test]
fn osc_7578_rejects_background_non_passthrough_and_non_terminal_states() {
    let mut app = remote_app_with_config(
        "[ui]\nconfirm_close = false\n[keys]\npane_nav_passthrough = [\"nvim\"]\n",
    );
    set_remote_terminals(&mut app, "zsh", "nvim");
    assert_eq!(focused(&app), "cc2/pa");

    // Background pane (even with nvim foreground) is rejected.
    send_osc(&mut app, "cc2/t2", b"\x1b]7578;rodeo;focus;left\x07");
    assert_eq!(focused(&app), "cc2/pa");

    // Focused non-passthrough pane (zsh) without recent passthrough is rejected.
    send_osc(&mut app, "cc2/t1", b"\x1b]7578;rodeo;focus;right\x07");
    assert_eq!(focused(&app), "cc2/pa");

    // Switch focused pane to nvim so only mode/overlay/popup guards block.
    set_remote_terminals(&mut app, "nvim", "nvim");

    for mode in [Mode::Prefix, Mode::Navigate, Mode::Resize, Mode::Copy] {
        app.view.mode = mode;
        send_osc(&mut app, "cc2/t1", b"\x1b]7578;rodeo;focus;right\x07");
        assert_eq!(focused(&app), "cc2/pa", "rejected in mode {mode:?}");
    }
    app.view.mode = Mode::Terminal;

    // Overlay open rejects OSC nav.
    app.run_action(Action::Help);
    assert!(app.view.overlay.is_some());
    send_osc(&mut app, "cc2/t1", b"\x1b]7578;rodeo;focus;right\x07");
    assert_eq!(focused(&app), "cc2/pa");
    app.view.overlay = None;

    // Sanity check: once back in clean Terminal mode, the same OSC succeeds.
    send_osc(&mut app, "cc2/t1", b"\x1b]7578;rodeo;focus;right\x07");
    assert_eq!(focused(&app), "cc2/pb");
}

#[test]
fn osc_7578_multi_event_chunk_rechecks_focus_per_event() {
    let mut app = remote_app_with_config(
        "[ui]\nconfirm_close = false\n[keys]\npane_nav_passthrough = [\"nvim\"]\n",
    );
    set_remote_terminals(&mut app, "nvim", "nvim");
    app.run_action(Action::Zoom);
    assert!(app.view.is_zoomed("cc2/tb1"));

    // First two events execute (unzoom, move focus to cc2/pb); the third event
    // from the now-unfocused cc2/t1 must be rejected.
    send_osc(
        &mut app,
        "cc2/t1",
        b"\x1b]7578;rodeo;unzoom\x07\x1b]7578;rodeo;focus;right\x07\x1b]7578;rodeo;focus;left\x07",
    );
    assert!(!app.view.is_zoomed("cc2/tb1"));
    assert_eq!(focused(&app), "cc2/pb");
}
