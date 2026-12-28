use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};
use tokio_util::codec::{FramedRead, FramedWrite};

use crate::env::Env;
use crate::error::{HcError, Mismatch, RemoteError};
use crate::model::Hello;
use crate::paths::Paths;
use crate::start::{find_hc, start_server};
use crate::wire::{CONTROL, Codec, Frame, Incoming, Kind, read_size};

pub const GENERATION: u32 = 1;
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
const RESEND_CLOSE_COOLDOWN: Duration = Duration::from_millis(250);
const MAX_CLOSING: usize = 1024;
pub const METHODS: [&str; 19] = [
    "hello",
    "server.status",
    "terminal.run",
    "terminal.list",
    "terminal.get",
    "terminal.kill",
    "terminal.keep",
    "terminal.label",
    "terminal.read",
    "terminal.put",
    "terminal.attach",
    "events.subscribe",
    "doc.get",
    "doc.set",
    "machine.list",
    "machine.exec",
    "machine.rename",
    "machine.rm",
    "machine.connect",
];

#[derive(Debug)]
pub(crate) enum Chunk {
    Data(Bytes),
    Resize(u16, u16),
    Close(Bytes),
}

type Opened = (Value, Option<mpsc::UnboundedReceiver<Chunk>>);

struct Pending {
    reply: oneshot::Sender<Result<Opened, HcError>>,
    opens: bool,
}

enum Channel {
    Early(Vec<Chunk>),
    Open(mpsc::UnboundedSender<Chunk>),
    Closing { last_close: Instant },
}

#[derive(Default)]
struct State {
    pending: HashMap<u64, Pending>,
    abandoned: HashSet<u64>,
    channels: HashMap<u32, Channel>,
    gone: bool,
}

impl State {
    fn insert_closing(&mut self, channel: u32, now: Instant) {
        if !matches!(self.channels.get(&channel), Some(Channel::Closing { .. })) {
            let mut closing = 0usize;
            let mut oldest: Option<(u32, Instant)> = None;
            for (&id, entry) in &self.channels {
                if let Channel::Closing { last_close } = entry {
                    closing += 1;
                    if oldest.is_none_or(|(_, at)| *last_close < at) {
                        oldest = Some((id, *last_close));
                    }
                }
            }
            if closing >= MAX_CLOSING
                && let Some((evict, _)) = oldest
            {
                self.channels.remove(&evict);
            }
        }
        self.channels
            .insert(channel, Channel::Closing { last_close: now });
    }

    fn deliver(&mut self, channel: u32, chunk: Chunk) -> bool {
        let ends = matches!(chunk, Chunk::Close(_));
        match self.channels.get_mut(&channel) {
            Some(Channel::Open(stream)) => {
                let _ = stream.send(chunk);
                if ends {
                    self.channels.remove(&channel);
                }
                false
            }
            Some(Channel::Closing { last_close }) => {
                if ends {
                    self.channels.remove(&channel);
                    return false;
                }
                let now = Instant::now();
                if now.saturating_duration_since(*last_close) >= RESEND_CLOSE_COOLDOWN {
                    *last_close = now;
                    true
                } else {
                    false
                }
            }
            Some(Channel::Early(chunks)) => {
                chunks.push(chunk);
                false
            }
            None => {
                if self.pending.values().any(|p| p.opens) {
                    self.channels.insert(channel, Channel::Early(vec![chunk]));
                    false
                } else if !self.abandoned.is_empty() || ends {
                    false
                } else {
                    self.insert_closing(channel, Instant::now());
                    true
                }
            }
        }
    }

    fn claim(&mut self, channel: u32) -> mpsc::UnboundedReceiver<Chunk> {
        let (stream, chunks) = mpsc::unbounded_channel();
        let mut closed = false;
        if let Some(Channel::Early(early)) = self.channels.remove(&channel) {
            for chunk in early {
                closed |= matches!(chunk, Chunk::Close(_));
                let _ = stream.send(chunk);
            }
        }
        if !closed {
            self.channels.insert(channel, Channel::Open(stream));
        }
        chunks
    }
}

struct Inner {
    out: mpsc::UnboundedSender<Frame>,
    state: Mutex<State>,
    next_id: AtomicU64,
}

impl Inner {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn send(&self, frame: Frame) -> Result<(), HcError> {
        self.out.send(frame).map_err(|_| HcError::Closed)
    }

    fn notify(&self, method: &str, params: &Value) {
        let note = json!({"jsonrpc": "2.0", "method": method, "params": params});
        if let Ok(payload) = serde_json::to_vec(&note) {
            let _ = self.send(Frame::new(CONTROL, Kind::Data, payload));
        }
    }

    /// Close a stream channel locally and on `hc`.
    ///
    /// Synthesizes a local `Chunk::Close` so open readers terminate immediately without
    /// waiting for `hc`, and keeps the channel in `Closing` so frames from a resurrected
    /// remote `hc` channel are dropped and met with a cooldown-throttled `CLOSE`.
    fn close(&self, channel: u32) -> Result<(), HcError> {
        let open = {
            let mut state = self.state();
            let removed = state.channels.remove(&channel);
            if !state.gone {
                state.insert_closing(channel, Instant::now());
            }
            match removed {
                Some(Channel::Open(stream)) => Some(stream),
                _ => None,
            }
        };
        if let Some(stream) = open {
            let _ = stream.send(Chunk::Close(Bytes::new()));
        }
        self.send(Frame::new(channel, Kind::Close, Bytes::new()))
    }
}

#[derive(Deserialize)]
struct Response {
    #[serde(default)]
    id: Option<u64>,
    #[serde(default)]
    result: Option<Value>,
    #[serde(default)]
    error: Option<RemoteError>,
}

fn outcome(response: Response) -> Result<Value, HcError> {
    match (response.result, response.error) {
        (_, Some(error)) => Err(HcError::Remote(error)),
        (Some(result), None) => Ok(result),
        (None, None) => Ok(Value::Null),
    }
}

fn channel_of(result: &Value) -> Option<u32> {
    result
        .get("channel")
        .and_then(Value::as_u64)
        .and_then(|id| u32::try_from(id).ok())
}

#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
    hello: Arc<Hello>,
    timeout: Duration,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("core", &self.hello.core)
            .field("version", &self.hello.version)
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

impl Client {
    pub async fn connect<T>(io: T) -> Result<Self, HcError>
    where
        T: AsyncRead + AsyncWrite + Send + 'static,
    {
        tokio::time::timeout(DEFAULT_TIMEOUT, handshake(io))
            .await
            .map_err(|_| HcError::Timeout {
                method: "hello".into(),
                after: DEFAULT_TIMEOUT,
            })?
    }

    pub async fn connect_unix(socket: &Path) -> Result<Self, HcError> {
        Self::connect(tokio::net::UnixStream::connect(socket).await?).await
    }

    pub async fn connect_env(env: &Env) -> Result<Self, HcError> {
        let paths = Paths::resolve(env)?;
        if let Ok(stream) = tokio::net::UnixStream::connect(&paths.socket).await {
            return Self::connect(stream).await;
        }
        if let Some(actual) = paths.listening_at().filter(|actual| {
            actual != &paths.socket && std::os::unix::net::UnixStream::connect(actual).is_ok()
        }) {
            return Err(HcError::Elsewhere {
                actual,
                expected: paths.socket,
            });
        }
        let bin = find_hc(env).await.ok_or(HcError::NoBinary)?;
        start_server(&bin, env).await?;
        Self::connect_unix(&paths.socket).await
    }

    pub fn hello(&self) -> &Hello {
        &self.hello
    }

    pub fn is_closed(&self) -> bool {
        self.inner.state().gone
    }

    pub const fn timeout(&self) -> Duration {
        self.timeout
    }

    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub async fn call<T: DeserializeOwned>(
        &self,
        method: &str,
        params: Value,
    ) -> Result<T, HcError> {
        self.call_within(method, params, self.timeout).await
    }

    pub async fn call_within<T: DeserializeOwned>(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<T, HcError> {
        let (result, _) = self.request(method, params, false, timeout).await?;
        Ok(serde_json::from_value(result)?)
    }

    pub(crate) async fn open(
        &self,
        method: &str,
        params: Value,
    ) -> Result<(Value, Link, mpsc::UnboundedReceiver<Chunk>), HcError> {
        let (result, chunks) = self.request(method, params, true, self.timeout).await?;
        let (Some(id), Some(chunks)) = (channel_of(&result), chunks) else {
            return Err(HcError::NoChannel(method.to_owned()));
        };
        let link = Link {
            id,
            inner: Arc::clone(&self.inner),
            open: AtomicBool::new(true),
        };
        Ok((result, link, chunks))
    }

    async fn request(
        &self,
        method: &str,
        params: Value,
        opens: bool,
        timeout: Duration,
    ) -> Result<Opened, HcError> {
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let (reply, answer) = oneshot::channel();
        {
            let mut state = self.inner.state();
            if state.gone {
                return Err(HcError::Closed);
            }
            state.pending.insert(id, Pending { reply, opens });
        }
        let mut waiting = Waiting {
            inner: &self.inner,
            id,
            opens,
            answer,
            done: false,
        };
        let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.inner.send(Frame::new(
            CONTROL,
            Kind::Data,
            serde_json::to_vec(&request)?,
        ))?;
        let answered = tokio::time::timeout(timeout, &mut waiting.answer).await;
        waiting.done = answered.is_ok();
        match answered {
            Ok(Ok(answer)) => answer,
            Ok(Err(_)) => Err(HcError::Closed),
            Err(_) => Err(HcError::Timeout {
                method: method.to_owned(),
                after: timeout,
            }),
        }
    }
}

struct Waiting<'a> {
    inner: &'a Inner,
    id: u64,
    opens: bool,
    answer: oneshot::Receiver<Result<Opened, HcError>>,
    done: bool,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        let mut state = self.inner.state();
        if state.pending.remove(&self.id).is_some() {
            if self.opens {
                state.abandoned.insert(self.id);
            }
            drop(state);
            self.inner
                .notify("$/cancelRequest", &json!({"id": self.id}));
            return;
        }
        drop(state);
        if let Ok(Ok((result, Some(_)))) = self.answer.try_recv()
            && let Some(channel) = channel_of(&result)
        {
            let _ = self.inner.close(channel);
        }
    }
}

async fn handshake<T>(io: T) -> Result<Client, HcError>
where
    T: AsyncRead + AsyncWrite + Send + 'static,
{
    let (read, mut write) = tokio::io::split(io);
    let hello = json!({
        "jsonrpc": "2.0", "id": 0, "method": "hello",
        "params": {"generation": GENERATION, "framed": true},
    });
    let mut line = serde_json::to_vec(&hello)?;
    line.push(b'\n');
    write.write_all(&line).await?;
    write.flush().await?;

    let mut frames = FramedRead::new(read, Codec::default());
    let Some(Incoming::Hello(reply)) = frames.next().await.transpose()? else {
        return Err(HcError::Closed);
    };
    let hello = match outcome(serde_json::from_slice(&reply)?) {
        Err(HcError::Remote(error)) if error.kind == "unsupported_generation" => {
            return Err(Mismatch::Generation(None).into());
        }
        result => serde_json::from_value::<Hello>(result?)?,
    };
    check(&hello)?;

    let (out, outbox) = mpsc::unbounded_channel();
    let inner = Arc::new(Inner {
        out,
        state: Mutex::default(),
        next_id: AtomicU64::new(1),
    });
    tokio::spawn(send_frames(
        FramedWrite::new(write, Codec::default()),
        outbox,
    ));
    tokio::spawn(read_frames(frames, Arc::clone(&inner)));
    Ok(Client {
        inner,
        hello: Arc::new(hello),
        timeout: DEFAULT_TIMEOUT,
    })
}

pub(crate) fn check(hello: &Hello) -> Result<(), Mismatch> {
    if hello.generation != GENERATION {
        return Err(Mismatch::Generation(Some(hello.generation)));
    }
    let missing: Vec<String> = METHODS
        .iter()
        .filter(|method| !hello.has_method(method))
        .map(|method| (*method).to_owned())
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(Mismatch::Methods(missing))
    }
}

async fn send_frames<W: AsyncWrite + Unpin>(
    mut sink: FramedWrite<W, Codec>,
    mut outbox: mpsc::UnboundedReceiver<Frame>,
) {
    while let Some(frame) = outbox.recv().await {
        if sink.feed(frame).await.is_err() {
            return;
        }
        while let Ok(frame) = outbox.try_recv() {
            if sink.feed(frame).await.is_err() {
                return;
            }
        }
        if sink.flush().await.is_err() {
            return;
        }
    }
}

async fn read_frames<R: AsyncRead + Unpin>(mut frames: FramedRead<R, Codec>, inner: Arc<Inner>) {
    while let Some(Ok(Incoming::Frame(frame))) = frames.next().await {
        route(&inner, frame);
    }
    let (pending, channels) = {
        let mut state = inner.state();
        state.gone = true;
        state.abandoned.clear();
        (
            std::mem::take(&mut state.pending),
            std::mem::take(&mut state.channels),
        )
    };
    drop(channels);
    for (_, waiting) in pending {
        let _ = waiting.reply.send(Err(HcError::Closed));
    }
}

fn route(inner: &Inner, frame: Frame) {
    let chunk = match (frame.channel, frame.kind) {
        (CONTROL, Kind::Data) => return reply(inner, &frame.payload),
        (CONTROL, _) => return,
        (_, Kind::Data) => Chunk::Data(frame.payload),
        (_, Kind::Close) => Chunk::Close(frame.payload),
        (_, Kind::Resize) => match read_size(&frame.payload) {
            Some((cols, rows)) => Chunk::Resize(cols, rows),
            None => return,
        },
        _ => return,
    };
    let resend_close = inner.state().deliver(frame.channel, chunk);
    if resend_close {
        let _ = inner.send(Frame::new(frame.channel, Kind::Close, Bytes::new()));
    }
}

fn reply(inner: &Inner, payload: &[u8]) {
    let Ok(response) = serde_json::from_slice::<Response>(payload) else {
        return;
    };
    let Some(id) = response.id else {
        return;
    };
    let mut state = inner.state();
    if state.abandoned.remove(&id) {
        if let Ok(result) = outcome(response)
            && let Some(channel) = channel_of(&result)
        {
            drop(state);
            let _ = inner.close(channel);
        }
        return;
    }
    let Some(waiting) = state.pending.remove(&id) else {
        return;
    };
    let answer = outcome(response).map(|result| {
        let chunks = channel_of(&result)
            .filter(|_| waiting.opens)
            .map(|channel| state.claim(channel));
        (result, chunks)
    });
    let _ = waiting.reply.send(answer);
}

pub(crate) struct Link {
    id: u32,
    inner: Arc<Inner>,
    open: AtomicBool,
}

impl Link {
    pub(crate) const fn id(&self) -> u32 {
        self.id
    }

    pub(crate) fn send(&self, kind: Kind, payload: impl Into<Bytes>) -> Result<(), HcError> {
        self.inner.send(Frame::new(self.id, kind, payload))
    }

    pub(crate) fn credit(&self, consumed: usize) {
        if consumed > 0 {
            let consumed = u32::try_from(consumed).unwrap_or(u32::MAX);
            let _ = self.send(Kind::Credit, consumed.to_le_bytes().to_vec());
        }
    }

    pub(crate) fn ended(&self) {
        self.open.store(false, Ordering::Release);
    }

    pub(crate) fn close(&self) -> Result<(), HcError> {
        if self.open.swap(false, Ordering::AcqRel) {
            self.inner.close(self.id)
        } else {
            Ok(())
        }
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hello(methods: &[&str], generation: u32) -> Hello {
        Hello {
            generation,
            version: "0.1.18".into(),
            core: crate::CoreInfo::default(),
            framed: true,
            methods: methods.iter().map(|m| (*m).to_owned()).collect(),
            features: Vec::new(),
        }
    }

    #[test]
    fn gates_on_generation_and_methods() {
        assert_eq!(check(&hello(&METHODS, 1)), Ok(()));
        assert_eq!(
            check(&hello(&METHODS, 2)),
            Err(Mismatch::Generation(Some(2)))
        );
        assert_eq!(
            check(&hello(&METHODS[..18], 1)),
            Err(Mismatch::Methods(vec!["machine.connect".into()]))
        );
    }

    #[test]
    fn closing_channels_are_bounded_by_evicting_oldest() {
        let mut state = State::default();
        let base = Instant::now();
        let (open_tx, _open_rx) = mpsc::unbounded_channel();
        state.channels.insert(99_999, Channel::Open(open_tx));

        let cap = u32::try_from(MAX_CLOSING).unwrap();
        for i in 0..cap {
            state.insert_closing(i + 1, base + Duration::from_millis(u64::from(i)));
        }
        let extra = cap + 1;
        state.insert_closing(extra, base + Duration::from_millis(u64::from(extra)));

        assert!(!state.channels.contains_key(&1));
        assert!(matches!(
            state.channels.get(&2),
            Some(Channel::Closing { .. })
        ));
        assert!(matches!(
            state.channels.get(&extra),
            Some(Channel::Closing { .. })
        ));
        assert!(matches!(
            state.channels.get(&99_999),
            Some(Channel::Open(_))
        ));
        let closing_count = state
            .channels
            .values()
            .filter(|c| matches!(c, Channel::Closing { .. }))
            .count();
        assert_eq!(closing_count, MAX_CLOSING);
    }
}
