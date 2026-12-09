// Real TCP/HTTP/1.1 mock server dùng chung cho test adapter (T05/T28).
// Trước đây nằm inline trong tests/e2e_acceptance.rs; tách ra để provider_contract
// cũng kiểm được quota HTTP attempt trên transport thật.

use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct RecordedHttpRequest {
    pub method: String,
    pub path: String,
    pub headers: BTreeMap<String, String>,
    pub body: String,
}

#[derive(Debug, Clone)]
pub struct ScriptedHttpResponse {
    pub status: u16,
    pub reason: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub chunked_sse_events: Option<Vec<Vec<u8>>>,
}

impl ScriptedHttpResponse {
    pub fn json(status: u16, body: impl Into<String>) -> Self {
        let reason = match status {
            200 => "OK",
            400 => "Bad Request",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            429 => "Too Many Requests",
            500 => "Internal Server Error",
            503 => "Service Unavailable",
            _ => "Status",
        };
        Self {
            status,
            reason: reason.to_string(),
            headers: vec![("Content-Type".to_string(), "application/json".to_string())],
            body: body.into().into_bytes(),
            chunked_sse_events: None,
        }
    }

    pub fn unauthorized_invalid_key() -> Self {
        Self::json(
            401,
            r#"{"error":{"message":"Incorrect API key provided","type":"invalid_request_error","param":null,"code":"invalid_api_key"}}"#,
        )
    }

    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub fn sse_chunks(chunks: Vec<Vec<u8>>) -> Self {
        Self {
            status: 200,
            reason: "OK".to_string(),
            headers: vec![
                (
                    "Content-Type".to_string(),
                    "text/event-stream; charset=utf-8".to_string(),
                ),
                ("Cache-Control".to_string(), "no-cache".to_string()),
            ],
            body: Vec::new(),
            chunked_sse_events: Some(chunks),
        }
    }
}

pub struct LocalOpenAiServer {
    addr: std::net::SocketAddr,
    responses: Arc<Mutex<VecDeque<ScriptedHttpResponse>>>,
    recorded: Arc<Mutex<Vec<RecordedHttpRequest>>>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl LocalOpenAiServer {
    pub fn start(scripted_responses: Vec<ScriptedHttpResponse>) -> Self {
        let listener =
            TcpListener::bind("127.0.0.1:0").expect("bind 127.0.0.1:0 for mock HTTP server");
        listener
            .set_nonblocking(true)
            .expect("set_nonblocking on mock HTTP listener");
        let addr = listener.local_addr().expect("listener local_addr");

        let responses = Arc::new(Mutex::new(VecDeque::from(scripted_responses)));
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));

        let resp_ref = Arc::clone(&responses);
        let rec_ref = Arc::clone(&recorded);
        let stop_ref = Arc::clone(&stop);

        let worker = thread::spawn(move || {
            while !stop_ref.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _peer)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                        handle_connection(stream, &resp_ref, &rec_ref);
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            addr,
            responses,
            recorded,
            stop,
            worker: Some(worker),
        }
    }

    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn base_url_v1(&self) -> String {
        format!("http://{}/v1", self.addr)
    }

    pub fn enqueue_response(&self, response: ScriptedHttpResponse) {
        self.responses
            .lock()
            .expect("lock responses queue")
            .push_back(response);
    }

    pub fn recorded_requests(&self) -> Vec<RecordedHttpRequest> {
        self.recorded
            .lock()
            .expect("lock recorded requests")
            .clone()
    }
}

impl Drop for LocalOpenAiServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

fn handle_connection(
    mut stream: TcpStream,
    responses: &Arc<Mutex<VecDeque<ScriptedHttpResponse>>>,
    recorded: &Arc<Mutex<Vec<RecordedHttpRequest>>>,
) {
    let Ok(cloned) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(cloned);

    let mut request_line = String::new();
    if reader.read_line(&mut request_line).is_err() || request_line.trim().is_empty() {
        return;
    }
    let mut parts = request_line
        .trim_end_matches(['\r', '\n'])
        .split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let path = parts.next().unwrap_or_default().to_string();

    let mut headers = BTreeMap::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).is_err() {
            return;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let content_len = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body_bytes = vec![0u8; content_len];
    if content_len > 0 && reader.read_exact(&mut body_bytes).is_err() {
        return;
    }
    let body = String::from_utf8_lossy(&body_bytes).to_string();

    recorded
        .lock()
        .expect("lock recorded")
        .push(RecordedHttpRequest {
            method,
            path,
            headers,
            body,
        });

    let response = responses
        .lock()
        .expect("lock responses")
        .pop_front()
        .unwrap_or_else(|| {
            ScriptedHttpResponse::json(
                500,
                r#"{"error":{"message":"No scripted response queued","type":"mock_error"}}"#,
            )
        });

    let mut head = format!("HTTP/1.1 {} {}\r\n", response.status, response.reason);
    for (k, v) in &response.headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("Connection: close\r\n");

    if let Some(chunks) = response.chunked_sse_events {
        head.push_str("Transfer-Encoding: chunked\r\n\r\n");
        let _ = stream.write_all(head.as_bytes());
        for chunk in chunks {
            let size_line = format!("{:x}\r\n", chunk.len());
            let _ = stream.write_all(size_line.as_bytes());
            let _ = stream.write_all(&chunk);
            let _ = stream.write_all(b"\r\n");
        }
        let _ = stream.write_all(b"0\r\n\r\n");
    } else {
        head.push_str(&format!("Content-Length: {}\r\n\r\n", response.body.len()));
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(&response.body);
    }
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Both);
}
