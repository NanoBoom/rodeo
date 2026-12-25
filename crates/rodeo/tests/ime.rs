mod common;

use std::cell::RefCell;
use std::rc::Rc;

use common::{Harness, run};
use crossterm::event::{Event, KeyCode, KeyModifiers};
use rodeo::app::Msg;
use rodeo::input_source::PrefixInputSource;
use rodeo::view::Mode;

const HIDE: &str = "printf '\\033[?25l'; echo hidden-now\r";

struct RecordingInputSource(Rc<RefCell<Vec<&'static str>>>);

impl PrefixInputSource for RecordingInputSource {
    fn switch_to_ascii(&mut self) {
        self.0.borrow_mut().push("ascii");
    }

    fn restore(&mut self) {
        self.0.borrow_mut().push("restore");
    }
}

fn attach_recorder(h: &mut Harness) -> Rc<RefCell<Vec<&'static str>>> {
    let log = Rc::new(RefCell::new(Vec::new()));
    h.runner
        .set_input_source(Box::new(RecordingInputSource(log.clone())));
    log
}

fn recorded(log: &Rc<RefCell<Vec<&'static str>>>) -> Vec<&'static str> {
    log.borrow().clone()
}

async fn hidden(h: &mut Harness) {
    h.typed(HIDE).await;
    let address = h.focused_address().expect("a pane");
    h.until("the cursor hidden", |h| {
        h.pane_text(&address).contains("\nhidden-now")
            && !h
                .app()
                .panes
                .get(&address)
                .expect("pane")
                .term
                .cursor()
                .visible
    })
    .await;
    h.screen();
}

fn bar_shown(h: &mut Harness) -> bool {
    h.screen();
    h.host_output().contains("\x1b[6 q")
}

#[test]
fn a_hidden_cursor_stays_hidden_by_default() {
    run(|| async {
        let mut h =
            Harness::with_config("[experimental]\ncjk_ime_cursor_shape = \"steady_bar\"\n").await;
        h.ready().await;
        hidden(&mut h).await;
        assert!(!bar_shown(&mut h));
    });
}

#[test]
fn the_ime_option_reveals_the_hidden_cursor_with_its_shape() {
    run(|| async {
        let mut h = Harness::with_config(
            "[experimental]\nreveal_hidden_cursor_for_cjk_ime = true\ncjk_ime_cursor_shape = \"steady_bar\"\n",
        )
        .await;
        h.ready().await;
        hidden(&mut h).await;
        assert!(bar_shown(&mut h));
    });
}

#[test]
fn the_agent_filter_skips_other_programs() {
    run(|| async {
        let mut h = Harness::with_config(
            "[experimental]\nreveal_hidden_cursor_for_cjk_ime = true\ncjk_ime_agents = [\"claude\"]\ncjk_ime_cursor_shape = \"steady_bar\"\n",
        )
        .await;
        h.ready().await;
        hidden(&mut h).await;
        assert!(!bar_shown(&mut h), "a plain shell is not claude");
    });
}

#[test]
fn input_source_does_not_switch_by_default() {
    run(|| async {
        let mut h = Harness::start().await;
        h.ready().await;
        let log = attach_recorder(&mut h);

        h.press(KeyCode::Char('b'), KeyModifiers::CONTROL).await;
        assert_eq!(h.app().view.mode, Mode::Prefix);
        h.press(KeyCode::Esc, KeyModifiers::NONE).await;
        assert_eq!(h.app().view.mode, Mode::Terminal);

        assert!(recorded(&log).is_empty(), "{:?}", recorded(&log));
    });
}

#[test]
fn input_source_switches_in_prefix_and_resize_and_restores_on_exit() {
    run(|| async {
        let mut h =
            Harness::with_config("[experimental]\nswitch_ascii_input_source_in_prefix = true\n")
                .await;
        h.ready().await;
        let log = attach_recorder(&mut h);

        h.press(KeyCode::Char('b'), KeyModifiers::CONTROL).await;
        assert_eq!(h.app().view.mode, Mode::Prefix);
        assert_eq!(recorded(&log), vec!["ascii"]);

        h.press(KeyCode::Esc, KeyModifiers::NONE).await;
        assert_eq!(h.app().view.mode, Mode::Terminal);
        assert_eq!(recorded(&log), vec!["ascii", "restore"]);

        // Entering Resize through Prefix stays in ASCII without spurious restore/reswitch.
        log.borrow_mut().clear();
        h.prefix_char('r').await;
        assert_eq!(h.app().view.mode, Mode::Resize);
        assert_eq!(recorded(&log), vec!["ascii"]);

        h.press(KeyCode::Esc, KeyModifiers::NONE).await;
        assert_eq!(h.app().view.mode, Mode::Terminal);
        assert_eq!(recorded(&log), vec!["ascii", "restore"]);
    });
}

#[test]
fn input_source_follows_overlay_text_input_and_command_states() {
    run(|| async {
        let mut h =
            Harness::with_config("[experimental]\nswitch_ascii_input_source_in_prefix = true\n")
                .await;
        h.ready().await;
        let log = attach_recorder(&mut h);

        // Text-input overlay (Rename workspace) restores the input source.
        h.prefix_char('W').await;
        assert!(h.app().view.overlay.is_some());
        assert_eq!(recorded(&log), vec!["ascii", "restore"]);
        h.press(KeyCode::Esc, KeyModifiers::NONE).await;
        assert!(h.app().view.overlay.is_none());
        assert_eq!(recorded(&log), vec!["ascii", "restore"]);

        // Command overlay (Settings) keeps ASCII active until closed.
        log.borrow_mut().clear();
        h.prefix_char('s').await;
        assert!(h.app().view.overlay.is_some());
        assert_eq!(recorded(&log), vec!["ascii"]);
        h.press(KeyCode::Esc, KeyModifiers::NONE).await;
        assert_eq!(recorded(&log), vec!["ascii", "restore"]);

        // Help starts in ASCII browse mode, restores when entering search, switches back on Esc.
        log.borrow_mut().clear();
        h.prefix_char('?').await;
        assert!(h.app().view.overlay.is_some());
        assert_eq!(recorded(&log), vec!["ascii"]);

        h.press(KeyCode::Char('/'), KeyModifiers::NONE).await;
        assert_eq!(recorded(&log), vec!["ascii", "restore"]);

        h.press(KeyCode::Esc, KeyModifiers::NONE).await;
        assert!(h.app().view.overlay.is_some());
        assert_eq!(recorded(&log), vec!["ascii", "restore", "ascii"]);

        h.press(KeyCode::Esc, KeyModifiers::NONE).await;
        assert!(h.app().view.overlay.is_none());
        assert_eq!(recorded(&log), vec!["ascii", "restore", "ascii", "restore"]);
    });
}

#[test]
fn input_source_defers_restore_while_unfocused_until_focus_gained() {
    run(|| async {
        let mut h =
            Harness::with_config("[experimental]\nswitch_ascii_input_source_in_prefix = true\n")
                .await;
        h.ready().await;
        let log = attach_recorder(&mut h);

        h.press(KeyCode::Char('b'), KeyModifiers::CONTROL).await;
        assert_eq!(recorded(&log), vec!["ascii"]);

        h.send(Event::FocusLost);
        h.pump().await;
        assert!(!h.app().view.host_focused);
        assert_eq!(recorded(&log), vec!["ascii"]);

        // Leaving Prefix while unfocused still defers restoration.
        h.press(KeyCode::Esc, KeyModifiers::NONE).await;
        assert_eq!(h.app().view.mode, Mode::Terminal);
        assert_eq!(recorded(&log), vec!["ascii"]);

        h.send(Event::FocusGained);
        h.pump().await;
        assert!(h.app().view.host_focused);
        assert_eq!(recorded(&log), vec!["ascii", "restore"]);
    });
}

#[test]
fn input_source_restores_immediately_when_disabled_by_config_reload() {
    run(|| async {
        let mut h =
            Harness::with_config("[experimental]\nswitch_ascii_input_source_in_prefix = true\n")
                .await;
        h.ready().await;
        let log = attach_recorder(&mut h);

        h.press(KeyCode::Char('b'), KeyModifiers::CONTROL).await;
        assert_eq!(h.app().view.mode, Mode::Prefix);
        assert_eq!(recorded(&log), vec!["ascii"]);

        std::fs::write(
            &h.config_path,
            "[experimental]\nswitch_ascii_input_source_in_prefix = false\n",
        )
        .expect("write config");
        let _ = h.runner.sender().send(Msg::Apply {
            generation: None,
            apply: Box::new(rodeo::app::App::reload_config),
        });
        h.pump().await;

        assert_eq!(h.app().view.mode, Mode::Prefix);
        assert_eq!(recorded(&log), vec!["ascii", "restore"]);
    });
}
