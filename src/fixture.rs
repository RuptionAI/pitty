//! A scripted HTTP server on 127.0.0.1 for tests, so that none of them reaches
//! a model provider, Organize, or the internet.
use serde_json::Value;
use std::{
    io::{Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::Duration,
};

/// One answer, given to the next request.
pub(crate) struct Answer {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}
impl Answer {
    pub fn new(status: u16, body: Value) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: body.to_string(),
        }
    }
    pub fn ok(body: Value) -> Self {
        Self::new(200, body)
    }
    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }
    pub fn retry(self, seconds: u64) -> Self {
        self.header("Retry-After", &seconds.to_string())
    }
}

/// A request as it arrived.
#[derive(Clone, Debug)]
pub(crate) struct Request {
    pub line: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}
impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header, _)| header.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

/// The running server. Dropping it stops the thread.
pub(crate) struct Served {
    pub base: String,
    requests: Arc<Mutex<Vec<Request>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}
impl Served {
    pub fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }
}
impl Drop for Served {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn read(socket: &mut TcpStream) -> Option<Request> {
    socket.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let mut input = Vec::new();
    let mut chunk = [0; 8192];
    let end = loop {
        if let Some(index) = input.windows(4).position(|part| part == b"\r\n\r\n") {
            break index + 4;
        }
        match socket.read(&mut chunk) {
            Ok(count) if count > 0 && input.len() < 16 * 1024 * 1024 => {
                input.extend_from_slice(&chunk[..count]);
            }
            _ => return None,
        }
    };
    let head = String::from_utf8_lossy(&input[..end]).into_owned();
    let mut lines = head.lines();
    let line = lines.next()?.to_string();
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().into(), value.trim().into()))
        .collect();
    let length: usize = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.parse().ok())
        .unwrap_or(0);
    while input.len() < end + length {
        match socket.read(&mut chunk) {
            Ok(count) if count > 0 => input.extend_from_slice(&chunk[..count]),
            _ => return None,
        }
    }
    Some(Request {
        line,
        headers,
        body: input[end..end + length].to_vec(),
    })
}

/// Answer each request with the next of `answers`. A request past the last one
/// gets a 500, so a test sees a request it did not expect.
pub(crate) fn serve(answers: Vec<Answer>) -> Served {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let (seen, stopped) = (requests.clone(), stop.clone());
    let thread = std::thread::spawn(move || {
        let mut answers = answers.into_iter();
        while !stopped.load(Ordering::SeqCst) {
            let Ok((mut socket, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(2));
                continue;
            };
            // An accepted socket may inherit nonblocking mode (macOS).
            socket.set_nonblocking(false).unwrap();
            let Some(request) = read(&mut socket) else {
                continue;
            };
            seen.lock().unwrap().push(request);
            let answer = answers.next().unwrap_or_else(|| {
                Answer::new(
                    500,
                    serde_json::json!({"error":{"message":"The test expected no more requests."}}),
                )
            });
            let mut head = format!(
                "HTTP/1.1 {} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
                answer.status,
                answer.body.len()
            );
            for (name, value) in &answer.headers {
                head.push_str(&format!("{name}: {value}\r\n"));
            }
            head.push_str("\r\n");
            let _ = socket
                .write_all(head.as_bytes())
                .and_then(|()| socket.write_all(answer.body.as_bytes()));
            let _ = socket.shutdown(Shutdown::Write);
        }
    });
    Served {
        base,
        requests,
        stop,
        thread: Some(thread),
    }
}
