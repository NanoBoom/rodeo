use std::io::{self, Write};
use std::time::{Duration, Instant};

use ratatui::Terminal;
use ratatui::backend::Backend;
use ratatui::layout::Rect;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::app::{App, Msg, Options};

const FRAME: Duration = Duration::from_millis(8);
const TICK: Duration = Duration::from_millis(250);
const IDLE: Duration = Duration::from_secs(3600);
const BATCH: usize = 512;

pub struct Runner<B: Backend> {
    pub app: App,
    pub terminal: Terminal<B>,
    out: Box<dyn Write>,
    rx: UnboundedReceiver<Msg>,
    tx: UnboundedSender<Msg>,
    last_draw: Option<Instant>,
    input_source: Box<dyn crate::input_source::PrefixInputSource>,
    ascii_input_active: bool,
}

impl<B: Backend> Runner<B>
where
    B::Error: Send + Sync + 'static,
{
    pub fn new(options: Options, backend: B, out: Box<dyn Write>) -> io::Result<Self> {
        let (tx, rx) = unbounded_channel();
        let terminal = Terminal::new(backend).map_err(io::Error::other)?;
        let size = terminal.size().map_err(io::Error::other)?;
        let mut app = App::new(options, tx.clone());
        app.start(Rect::new(0, 0, size.width, size.height));
        if let Err(error) = crate::api::ctl::start_server(&mut app, tx.clone()) {
            tracing::warn!(%error, "cannot start ctl socket listener");
        }
        let ticker = tx.clone();
        tokio::task::spawn_local(async move {
            let mut interval = tokio::time::interval(TICK);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                interval.tick().await;
                if ticker.send(Msg::Tick).is_err() {
                    return;
                }
            }
        });
        Ok(Self {
            app,
            terminal,
            out,
            rx,
            tx,
            last_draw: None,
            input_source: Box::new(crate::input_source::NoopInputSource),
            ascii_input_active: false,
        })
    }

    #[must_use]
    pub fn with_input_source(
        mut self,
        source: Box<dyn crate::input_source::PrefixInputSource>,
    ) -> Self {
        self.input_source = source;
        self.ascii_input_active = false;
        self.sync_input_source();
        self
    }

    pub fn set_input_source(&mut self, source: Box<dyn crate::input_source::PrefixInputSource>) {
        self.input_source.restore();
        self.input_source = source;
        self.ascii_input_active = false;
        self.sync_input_source();
    }

    fn sync_input_source(&mut self) {
        if !self.app.view.host_focused {
            return;
        }
        let desired = self
            .app
            .config
            .experimental
            .switch_ascii_input_source_in_prefix
            && self.app.wants_ascii_input();
        if desired == self.ascii_input_active {
            return;
        }
        self.ascii_input_active = desired;
        if desired {
            self.input_source.switch_to_ascii();
        } else {
            self.input_source.restore();
        }
    }

    pub fn sender(&self) -> UnboundedSender<Msg> {
        self.tx.clone()
    }

    pub async fn step(&mut self) -> bool {
        let now = Instant::now();
        let held = self.app.hold(now);
        let wait = match (self.app.dirty, held) {
            (false, _) => IDLE,
            (true, Some(until)) => until.saturating_duration_since(now),
            (true, None) => self
                .last_draw
                .map_or(Duration::ZERO, |at| FRAME.saturating_sub(at.elapsed())),
        };
        if self.app.dirty && held.is_none() && wait.is_zero() {
            self.draw();
            return !self.app.quit;
        }
        tokio::select! {
            msg = self.rx.recv() => match msg {
                Some(msg) => {
                    self.app.handle(msg);
                    for _ in 0..BATCH {
                        match self.rx.try_recv() {
                            Ok(msg) => self.app.handle(msg),
                            Err(_) => break,
                        }
                    }
                    self.sync_input_source();
                }
                None => self.app.quit = true,
            },
            () = tokio::time::sleep(wait) => {}
        }
        if self.app.dirty
            && self.last_draw.is_none_or(|at| at.elapsed() >= FRAME)
            && self.app.hold(Instant::now()).is_none()
        {
            self.draw();
        }
        !self.app.quit
    }

    pub async fn run(&mut self) {
        while self.step().await {}
        if self.ascii_input_active {
            self.input_source.restore();
            self.ascii_input_active = false;
        }
        self.app.shutdown();
        self.flush();
        self.app.end_popup().await;
    }

    pub fn draw(&mut self) {
        self.app.relayout();
        self.app.update_title();
        if self.app.full_redraw {
            self.app.full_redraw = false;
            let _ = self.terminal.clear();
        }
        let app = &mut self.app;
        if let Err(error) = self.terminal.draw(|frame| crate::render::draw(app, frame)) {
            tracing::error!(%error, "draw failed");
        }
        self.app.dirty = false;
        self.last_draw = Some(Instant::now());
        self.flush();
    }

    fn flush(&mut self) {
        let bytes = self.app.take_output();
        if !bytes.is_empty() {
            let _ = self.out.write_all(&bytes);
        }
        let _ = self.out.flush();
    }
}
