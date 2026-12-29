//! A scripted HTTP/1.1 server for the recorded-exchange oracles (`anilist_http.json`): std
//! only, one thread, on `127.0.0.1:0`. It answers the n-th request with the n-th reply of the
//! script, closes every connection after its reply, and records each request the way the Go
//! generator does: method, path (with its query), the `Authorization`, `Content-Type`,
//! `Accept` and `User-Agent` headers (when sent), and the GraphQL body's `query` and `variables` (null when the body has none).
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;

/// One scripted reply: `{status, headers, body}`, or a body in `body_b64` (bytes that are
/// not UTF-8) or `body_gen` (a large generated body).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Reply {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub body_b64: Option<String>,
    #[serde(default)]
    pub body_gen: Option<BodyGen>,
}

/// A generated body: `head`, then `repeat` `count` times, then `tail`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct BodyGen {
    pub head: String,
    pub repeat: String,
    pub count: usize,
    pub tail: String,
}

impl Reply {
    /// The body's bytes: `body_gen`, else `body_b64` decoded, else `body`.
    pub fn bytes(&self) -> Vec<u8> {
        use base64::Engine as _;
        if let Some(g) = &self.body_gen {
            let mut out =
                Vec::with_capacity(g.head.len() + g.repeat.len() * g.count + g.tail.len());
            out.extend_from_slice(g.head.as_bytes());
            for _ in 0..g.count {
                out.extend_from_slice(g.repeat.as_bytes());
            }
            out.extend_from_slice(g.tail.as_bytes());
            return out;
        }
        if let Some(b) = &self.body_b64 {
            return base64::engine::general_purpose::STANDARD
                .decode(b)
                .expect("body_b64");
        }
        self.body.as_bytes().to_vec()
    }
}

/// One recorded request, in the oracle's shape.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub headers: BTreeMap<String, String>,
    pub query: String,
    pub variables: Value,
}

/// The headers that are recorded (when sent), spelled as the oracle spells them.
const RECORDED: [&str; 4] = ["Authorization", "Content-Type", "Accept", "User-Agent"];

pub struct Server {
    url: String,
    addr: SocketAddr,
    log: Arc<Mutex<Log>>,
    listener: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct Log {
    requests: Vec<Request>,
    served: usize,
    errors: Vec<String>,
}

impl Server {
    /// Starts serving `script`. A request past its end gets a 599 and is reported by
    /// `finish`.
    pub fn start(script: Vec<Reply>) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind 127.0.0.1:0");
        let addr = listener.local_addr().expect("local addr");
        let url = format!("http://{addr}");
        let log = Arc::new(Mutex::new(Log::default()));
        let shared = Arc::clone(&log);
        let handle = std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                // A client that stops reading a large body must not block the server.
                let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
                if serve(stream, &script, &shared) {
                    break;
                }
            }
        });
        Server {
            url,
            addr,
            log,
            listener: Some(handle),
        }
    }

    /// The base URL to hand the client, `http://127.0.0.1:<port>`.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The listener's address, for `reqwest::ClientBuilder::resolve(host, addr)`.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The requests so far, and how many replies were not used.
    pub fn finish(mut self, script_len: usize) -> (Vec<Request>, usize) {
        // Wake the accept loop with a connection that says "stop".
        if let Ok(mut s) = TcpStream::connect(self.url.trim_start_matches("http://")) {
            let _ = s.write_all(b"STOP / HTTP/1.1\r\n\r\n");
        }
        if let Some(h) = self.listener.take() {
            h.join().expect("fake server thread");
        }
        let log = self.log.lock().expect("log");
        assert!(log.errors.is_empty(), "fake server: {:?}", log.errors);
        (log.requests.clone(), script_len.saturating_sub(log.served))
    }
}

/// Serves one connection; true when it was the stop request.
fn serve(stream: TcpStream, script: &[Reply], log: &Mutex<Log>) -> bool {
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return false;
    }
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_owned();
    let path = parts.next().unwrap_or_default().to_owned();
    if method == "STOP" {
        return true;
    }
    let mut headers = BTreeMap::new();
    let mut length = 0usize;
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
            break;
        }
        let Some((k, v)) = h.trim_end().split_once(':') else {
            continue;
        };
        let v = v.trim().to_owned();
        if k.eq_ignore_ascii_case("content-length") {
            length = v.parse().unwrap_or(0);
        }
        if let Some(name) = RECORDED.iter().find(|n| n.eq_ignore_ascii_case(k)) {
            headers.insert((*name).to_owned(), v);
        }
    }
    let mut body = vec![0; length];
    let _ = reader.read_exact(&mut body);
    let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let mut log = log.lock().expect("log");
    log.requests.push(Request {
        method,
        path,
        headers,
        query: parsed["query"].as_str().unwrap_or_default().to_owned(),
        variables: parsed.get("variables").cloned().unwrap_or(Value::Null),
    });
    let n = log.served;
    let reply = script.get(n).cloned().unwrap_or_else(|| {
        log.errors
            .push(format!("request {} has no scripted reply", n + 1));
        Reply {
            status: 599,
            ..Reply::default()
        }
    });
    log.served += 1;
    drop(log);
    let body = reply.bytes();
    let mut out = format!("HTTP/1.1 {} X\r\n", reply.status);
    for (k, v) in &reply.headers {
        let _ = write!(out, "{k}: {v}\r\n");
    }
    let _ = write!(
        out,
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let mut out = out.into_bytes();
    out.extend_from_slice(&body);
    let mut stream = stream;
    let _ = stream.write_all(&out);
    let _ = stream.shutdown(Shutdown::Both);
    false
}
