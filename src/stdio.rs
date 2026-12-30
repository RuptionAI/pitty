//! Newline-delimited JSON-RPC over standard input and output, shared by the MCP
//! server (`mcp`), the Agent Client Protocol server (`acp`), and the client for
//! MCP servers (`mcp_client`): bounded frames in, deadline-checked replies out.
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{self, BufRead, Write},
    sync::{
        Arc,
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

pub(crate) const INPUT_LIMIT: usize = 8 * 1024 * 1024;
pub(crate) const POLL_INTERVAL: Duration = Duration::from_millis(40);

// A host that stops consuming stdout must not strand active subprocesses, so
// every reply has a deadline. Writes block on a dedicated thread
// while the protocol loop enforces that deadline. Making the descriptor
// nonblocking instead would change its shared open file description: when
// stdin and stdout are one terminal or socket, as in a manual launch from a
// shell, stdin reads would then fail with EAGAIN.
pub(crate) struct Transport {
    file: Arc<File>,
    frames: Option<SyncSender<Vec<u8>>>,
    written: Receiver<io::Result<()>>,
    writer: Option<JoinHandle<()>>,
    busy: bool,
    vanished: bool,
    /// Named in errors: "MCP" or "ACP".
    protocol: &'static str,
    /// How long one reply may wait for a host that has stopped reading.
    stall: Duration,
}
impl Transport {
    /// Writes through a duplicate of fd 1, so Rust's global stdout lock is
    /// never held by a blocked writer.
    #[cfg(unix)]
    pub(crate) fn stdout(protocol: &'static str, stall: Duration) -> Result<Self, String> {
        use std::os::fd::BorrowedFd;
        // SAFETY: stdout fd 1 remains owned by the process. Cloning
        // obtains a separately owned descriptor, without closing fd 1.
        let fd = unsafe { BorrowedFd::borrow_raw(1) }
            .try_clone_to_owned()
            .map_err(|e| format!("Cannot open {protocol} stdout: {e}"))?;
        Self::new(File::from(fd), protocol, stall)
    }
    #[cfg(not(unix))]
    pub(crate) fn stdout(protocol: &'static str, _: Duration) -> Result<Self, String> {
        Err(format!("{protocol} currently requires macOS or Linux."))
    }
    pub(crate) fn new(file: File, protocol: &'static str, stall: Duration) -> Result<Self, String> {
        let file = Arc::new(file);
        let target = file.clone();
        let (frames, queue) = mpsc::sync_channel::<Vec<u8>>(1);
        let (done, written) = mpsc::sync_channel(1);
        let writer = std::thread::Builder::new()
            .name("pitty-stdio-output".into())
            .spawn(move || {
                for frame in queue {
                    let result = (&*target).write_all(&frame);
                    let failed = result.is_err();
                    if done.send(result).is_err() || failed {
                        return;
                    }
                }
            })
            .map_err(|e| format!("Cannot start {protocol} output: {e}"))?;
        Ok(Self {
            file,
            frames: Some(frames),
            written,
            writer: Some(writer),
            busy: false,
            vanished: false,
            protocol,
            stall,
        })
    }
    pub(crate) fn send(
        &mut self,
        response: &Value,
        stopped: impl Fn() -> bool,
    ) -> Result<(), String> {
        let protocol = self.protocol;
        let stalled = format!(
            "{protocol} stdout stalled for {} seconds; local operations stopped.",
            self.stall.as_secs()
        );
        if self.busy {
            return Err(stalled);
        }
        let mut bytes = serde_json::to_vec(response).map_err(|e| e.to_string())?;
        bytes.push(b'\n');
        // The queue is empty whenever no write is outstanding; it is
        // closed only after a failed write has already been reported.
        let queued = match &self.frames {
            Some(frames) => frames.try_send(bytes).is_ok(),
            None => false,
        };
        if !queued {
            return Err(format!("{protocol} output is closed."));
        }
        self.busy = true;
        let deadline = Instant::now() + self.stall;
        loop {
            if stopped() {
                return Err(format!("{protocol} transport closed."));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(stalled);
            }
            match self.written.recv_timeout(left.min(POLL_INTERVAL)) {
                Ok(Ok(())) => {
                    self.busy = false;
                    return Ok(());
                }
                Ok(Err(error)) => {
                    self.busy = false;
                    // The reader is gone: a client that vanished, not a failure.
                    self.vanished = matches!(
                        error.kind(),
                        io::ErrorKind::BrokenPipe
                            | io::ErrorKind::ConnectionReset
                            | io::ErrorKind::NotConnected
                            | io::ErrorKind::WriteZero
                    );
                    return Err(format!("Cannot write {protocol} message: {error}"));
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    self.busy = false;
                    return Err(format!("{protocol} output stopped unexpectedly."));
                }
            }
        }
    }
    /// True once the reading end has gone away, checked without writing:
    /// POLLERR (Linux) or POLLHUP (macOS) for a closed pipe or socket.
    /// The descriptor is ours and valid, so POLLNVAL only means it cannot
    /// be polled, as for /dev/null on macOS; that is not a disconnect.
    #[cfg(unix)]
    pub(crate) fn disconnected(&self) -> bool {
        use std::os::fd::AsRawFd;
        let mut fd = libc::pollfd {
            fd: self.file.as_raw_fd(),
            events: libc::POLLOUT,
            revents: 0,
        };
        // SAFETY: one live repr(C) pollfd; a zero timeout never blocks.
        let ready = unsafe { libc::poll(&mut fd, 1, 0) };
        ready > 0 && fd.revents & (libc::POLLERR | libc::POLLHUP) != 0
    }
    #[cfg(not(unix))]
    pub(crate) fn disconnected(&self) -> bool {
        false
    }
    /// A write failed because the client stopped reading stdout.
    pub(crate) fn vanished(&self) -> bool {
        self.vanished
    }
}
impl Drop for Transport {
    fn drop(&mut self) {
        // An idle writer exits once its queue closes. A writer still
        // blocked on a stalled descriptor is left to process exit.
        self.frames = None;
        if !self.busy
            && let Some(writer) = self.writer.take()
        {
            let _ = writer.join();
        }
    }
}

/// One newline-delimited message, bounded before it is decoded. `None` is the
/// end of input.
pub(crate) fn read_frame(reader: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
    let mut frame = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return if frame.is_empty() {
                Ok(None)
            } else {
                Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "Messages must end with a newline.",
                ))
            };
        }
        let newline = available.iter().position(|&byte| byte == b'\n');
        let count = newline.unwrap_or(available.len());
        if frame.len().saturating_add(count) > INPUT_LIMIT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "A message exceeds 8 MiB.",
            ));
        }
        frame.extend_from_slice(&available[..count]);
        reader.consume(count + usize::from(newline.is_some()));
        if newline.is_some() {
            if frame.last() == Some(&b'\r') {
                frame.pop();
            }
            return Ok(Some(frame));
        }
    }
}

pub(crate) fn valid_id(id: &Value) -> bool {
    match id {
        Value::String(text) => text.len() <= 1024,
        Value::Number(number) => number.is_i64() || number.is_u64(),
        _ => false,
    }
}

pub(crate) fn rpc_result(id: Value, result: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":result})
}
pub(crate) fn rpc_error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}
