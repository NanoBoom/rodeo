use std::io::{IsTerminal, Read, Write};

use hc::AttachOptions;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;

const PREFIX: u8 = 0x02; // Ctrl+B

#[derive(Debug, Default)]
pub struct DetachFilter {
    pending_prefix: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterResult {
    pub forward: Vec<u8>,
    pub detach: bool,
}

impl DetachFilter {
    pub fn push(&mut self, input: &[u8]) -> FilterResult {
        let mut forward = Vec::with_capacity(input.len());
        for &byte in input {
            if self.pending_prefix {
                self.pending_prefix = false;
                if byte == b'q' {
                    return FilterResult {
                        forward,
                        detach: true,
                    };
                }
                if byte == PREFIX {
                    forward.push(PREFIX);
                    continue;
                }
                forward.push(PREFIX);
                forward.push(byte);
            } else if byte == PREFIX {
                self.pending_prefix = true;
            } else {
                forward.push(byte);
            }
        }
        FilterResult {
            forward,
            detach: false,
        }
    }
}

struct RawGuard;

impl RawGuard {
    fn enter() -> std::io::Result<Self> {
        crossterm::terminal::enable_raw_mode()?;
        Ok(Self)
    }
}

impl Drop for RawGuard {
    fn drop(&mut self) {
        let _ = crossterm::terminal::disable_raw_mode();
    }
}

pub async fn attach_terminal(
    client: &hc::Client,
    address: &str,
    _takeover: bool,
) -> Result<(), String> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Err("agent attach requires an interactive terminal (TTY)".to_owned());
    }
    let (cols, rows) = crossterm::terminal::size().unwrap_or((80, 24));
    let mut opts = AttachOptions::new(address, cols.max(2), rows.max(1));
    opts.observe = false;
    opts.resumed = false;
    opts.history = 2000;
    let attached = client
        .attach(&opts)
        .await
        .map_err(|e| format!("attach failed: {e}"))?;
    let (mut reader, writer) = attached.split();
    let _raw = RawGuard::enter().map_err(|e| format!("cannot enter raw mode: {e}"))?;
    let (stdin_tx, mut stdin_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin();
        let mut buf = [0u8; 4096];
        while let Ok(n) = stdin.read(&mut buf) {
            if n == 0 || stdin_tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let mut stdout = std::io::stdout();
    let mut filter = DetachFilter::default();
    let mut sigwinch = signal(SignalKind::window_change()).ok();

    loop {
        tokio::select! {
            _ = async {
                if let Some(s) = sigwinch.as_mut() {
                    let _ = s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                if let Ok((c, r)) = crossterm::terminal::size() {
                    let _ = writer.resize(c.max(2), r.max(1));
                }
            }
            out = reader.next() => match out {
                Some(hc::Output::Bytes(bytes)) => {
                    if stdout.write_all(&bytes).is_err() || stdout.flush().is_err() {
                        break;
                    }
                }
                Some(hc::Output::Resize { .. }) => {}
                Some(hc::Output::Closed(_)) | None => break,
            },
            chunk = stdin_rx.recv() => match chunk {
                None => break,
                Some(data) => {
                    let res = filter.push(&data);
                    if !res.forward.is_empty() && writer.input(res.forward).is_err() {
                        break;
                    }
                    if res.detach {
                        break;
                    }
                }
            }
        }
    }
    let _ = writer.close();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detach_filter_handles_detach_escape_and_split_reads() {
        let mut f = DetachFilter::default();
        assert_eq!(
            f.push(b"hello"),
            FilterResult {
                forward: b"hello".to_vec(),
                detach: false
            }
        );
        // Split across read boundary: ctrl+b alone then 'q'.
        assert_eq!(
            f.push(&[PREFIX]),
            FilterResult {
                forward: vec![],
                detach: false
            }
        );
        assert_eq!(
            f.push(b"qrest"),
            FilterResult {
                forward: vec![],
                detach: true
            }
        );
        // ctrl+b ctrl+b sends a single literal ctrl+b.
        let mut f2 = DetachFilter::default();
        assert_eq!(
            f2.push(&[PREFIX, PREFIX]),
            FilterResult {
                forward: vec![PREFIX],
                detach: false
            }
        );
        // ctrl+b followed by another byte forwards both.
        assert_eq!(
            f2.push(&[PREFIX, b'x']),
            FilterResult {
                forward: vec![PREFIX, b'x'],
                detach: false
            }
        );
    }
}
