//! Generic pure-`std` HTTP/1.1 Server-Sent Events (SSE) JSON telemetry client.
//!
//! Connects to a local HTTP SSE stream (e.g. `http://127.0.0.1:5005/stream`),
//! parses incoming JSON object frames on a background thread, and serves lock-free
//! dot-path numeric lookups (`world.y`, `att.vs`, `agl`) to `axis_holds` with
//! automatic fallback to screen capture whenever telemetry is disconnected or stale.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::config::{HttpCommandConfig, TelemetryConfig, TelemetryLedConfig};
use crate::ipc::CpitClient;

/// Result of querying the live SSE telemetry cache for an `axis_hold` tick.
#[derive(Clone, Debug, PartialEq)]
pub enum TelemetryRead {
    /// Connected and fresh (`age <= stale_ms`), and `active_field` (if set) is not `false`.
    Fresh {
        value: Option<f32>,
        rate: Option<f32>,
        monitor: Option<f32>,
    },
    /// Connected and fresh, but `active_field` is explicitly `false` (e.g. main menu).
    Inactive,
    /// Disconnected or stale (`age > stale_ms`) — caller should fall back to OCR.
    Unavailable,
}

#[derive(Clone, Debug)]
struct CachedFrame {
    json: Value,
    received_at: Instant,
}

/// Shared read-handle to the latest SSE JSON telemetry frame.
#[derive(Clone)]
pub struct TelemetryStore {
    latest: Arc<RwLock<Option<CachedFrame>>>,
    active_field: Option<String>,
    stale_after: Duration,
}

/// Result of querying a discrete state string or ratio from live telemetry.
#[derive(Clone, Debug, PartialEq)]
pub enum TelemetryScalar<T> {
    Fresh(Option<T>),
    Inactive,
    Unavailable,
}

impl TelemetryStore {
    #[cfg(test)]
    pub fn from_value_for_test(json: Value, active_field: Option<String>, stale_ms: u64) -> Self {
        Self {
            latest: Arc::new(RwLock::new(Some(CachedFrame {
                json,
                received_at: Instant::now(),
            }))),
            active_field,
            stale_after: Duration::from_millis(stale_ms),
        }
    }

    /// Queries `value_field`, optional `rate_field`, and optional `monitor_field`
    /// from the latest fresh telemetry frame.
    pub fn read_fields(
        &self,
        value_field: &str,
        rate_field: Option<&str>,
        monitor_field: Option<&str>,
    ) -> TelemetryRead {
        let guard = match self.latest.read() {
            Ok(g) => g,
            Err(_) => return TelemetryRead::Unavailable,
        };
        let Some(ref frame) = *guard else {
            return TelemetryRead::Unavailable;
        };
        if frame.received_at.elapsed() > self.stale_after {
            return TelemetryRead::Unavailable;
        }
        if let Some(ref af) = self.active_field {
            if lookup_bool(&frame.json, af) == Some(false) {
                return TelemetryRead::Inactive;
            }
        }
        let value = lookup_f32(&frame.json, value_field);
        let rate = rate_field.and_then(|f| lookup_f32(&frame.json, f));
        let monitor = monitor_field.and_then(|f| lookup_f32(&frame.json, f));
        TelemetryRead::Fresh {
            value,
            rate,
            monitor,
        }
    }

    /// Reads a dot-path field as a canonical string (numbers, booleans, or strings).
    pub fn read_string(&self, field: &str) -> TelemetryScalar<String> {
        let guard = match self.latest.read() {
            Ok(g) => g,
            Err(_) => return TelemetryScalar::Unavailable,
        };
        let Some(ref frame) = *guard else {
            return TelemetryScalar::Unavailable;
        };
        if frame.received_at.elapsed() > self.stale_after {
            return TelemetryScalar::Unavailable;
        }
        if let Some(ref af) = self.active_field {
            if lookup_bool(&frame.json, af) == Some(false) {
                return TelemetryScalar::Inactive;
            }
        }
        TelemetryScalar::Fresh(lookup_scalar_string(&frame.json, field))
    }

    /// Reads a dot-path field as `f32` (`Fresh(None)` when absent).
    pub fn read_number(&self, field: &str) -> TelemetryScalar<f32> {
        match self.read_string(field) {
            TelemetryScalar::Fresh(v) => {
                TelemetryScalar::Fresh(v.and_then(|s| s.parse::<f32>().ok()))
            }
            TelemetryScalar::Inactive => TelemetryScalar::Inactive,
            TelemetryScalar::Unavailable => TelemetryScalar::Unavailable,
        }
    }

    /// Reads a readiness ratio `value / max` (or raw `value` when `max_field` is `None`).
    pub fn read_ratio(&self, field: &str, max_field: Option<&str>) -> TelemetryScalar<f32> {
        let guard = match self.latest.read() {
            Ok(g) => g,
            Err(_) => return TelemetryScalar::Unavailable,
        };
        let Some(ref frame) = *guard else {
            return TelemetryScalar::Unavailable;
        };
        if frame.received_at.elapsed() > self.stale_after {
            return TelemetryScalar::Unavailable;
        }
        if let Some(ref af) = self.active_field {
            if lookup_bool(&frame.json, af) == Some(false) {
                return TelemetryScalar::Inactive;
            }
        }
        TelemetryScalar::Fresh(lookup_ratio(&frame.json, field, max_field))
    }
}

/// Background SSE subscriber handle owned by `cmd_run`.
pub struct TelemetrySubscriber {
    store: TelemetryStore,
    stop: Arc<AtomicBool>,
    profile_active: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl TelemetrySubscriber {
    pub fn spawn(
        cfg: TelemetryConfig,
        led_rules: Vec<TelemetryLedConfig>,
        socket_path: PathBuf,
        verbose: bool,
    ) -> Self {
        let latest = Arc::new(RwLock::new(None));
        let store = TelemetryStore {
            latest: Arc::clone(&latest),
            active_field: cfg.active_field.clone(),
            stale_after: Duration::from_millis(cfg.stale_ms),
        };
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let profile_active = Arc::new(AtomicBool::new(true));
        let worker_active = Arc::clone(&profile_active);

        let handle = thread::Builder::new()
            .name("cpit-hud-telem".to_string())
            .spawn(move || {
                run_sse_loop(
                    &cfg,
                    &latest,
                    &led_rules,
                    &socket_path,
                    &worker_stop,
                    &worker_active,
                    verbose,
                );
            })
            .ok();

        Self {
            store,
            stop,
            profile_active,
            handle,
        }
    }

    pub fn store(&self) -> TelemetryStore {
        self.store.clone()
    }

    pub fn set_profile_active(&self, active: bool) {
        self.profile_active.store(active, Ordering::Relaxed);
    }

    pub fn shutdown(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for TelemetrySubscriber {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Connects briefly to `cfg.url` and returns the first matching JSON object frame
/// within `timeout` (used by `cpit-hud test`).
pub fn fetch_one_frame(cfg: &TelemetryConfig, timeout: Duration) -> Result<Value, String> {
    let want_event = cfg.event.as_deref().unwrap_or("message");
    let mut reader = connect_sse(&cfg.url, timeout)?;
    let deadline = Instant::now() + timeout;
    let mut cur_event = String::from("message");
    let mut data_buf = String::new();
    let mut line = String::new();

    while Instant::now() < deadline {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {
                let trimmed = line.trim_end_matches(['\r', '\n']);
                if trimmed.is_empty() {
                    if !data_buf.is_empty() && cur_event == want_event {
                        if let Ok(val) = serde_json::from_str::<Value>(&data_buf) {
                            if val.is_object() {
                                return Ok(val);
                            }
                        }
                    }
                    cur_event.clear();
                    cur_event.push_str("message");
                    data_buf.clear();
                } else if let Some(ev) = trimmed.strip_prefix("event:") {
                    cur_event.clear();
                    cur_event.push_str(ev.trim());
                } else if let Some(data) = trimmed.strip_prefix("data:") {
                    if !data_buf.is_empty() {
                        data_buf.push('\n');
                    }
                    data_buf.push_str(data.trim_start());
                }
            }
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut =>
            {
                break;
            }
            Err(e) => return Err(format!("SSE read error: {e}")),
        }
    }
    Err("timed out waiting for SSE JSON frame".into())
}

/// Selects `toggle_body`/`toggle_bodies` if telemetry is fresh and `toggle_field == toggle_when_equals`,
/// otherwise returns `body`/`bodies` in order.
pub fn select_http_command_bodies(
    rule: &HttpCommandConfig,
    store: Option<&TelemetryStore>,
) -> Vec<Value> {
    if let (Some(store), Some(ref field), Some(ref expected)) =
        (store, &rule.toggle_field, &rule.toggle_when_equals)
    {
        if let TelemetryScalar::Fresh(Some(raw)) = store.read_string(field) {
            if raw == *expected {
                if !rule.toggle_bodies.is_empty() {
                    return rule.toggle_bodies.clone();
                }
                if let Some(ref tb) = rule.toggle_body {
                    return vec![tb.clone()];
                }
            }
        }
    }
    if !rule.bodies.is_empty() {
        rule.bodies.clone()
    } else if let Some(ref b) = rule.body {
        vec![b.clone()]
    } else {
        Vec::new()
    }
}

/// Sends a single local HTTP/1.1 `POST` with a JSON body and verifies a `2xx` status line.
pub fn post_json(url: &str, body: &Value, timeout: Duration) -> Result<(), String> {
    let (host_port, host_header, path) = parse_http_url(url)?;
    let payload = serde_json::to_vec(body).map_err(|e| format!("serialize JSON: {e}"))?;
    let mut stream =
        TcpStream::connect(&host_port).map_err(|e| format!("connect {host_port}: {e}"))?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|e| format!("set_read_timeout: {e}"))?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|e| format!("set_write_timeout: {e}"))?;

    let header = format!(
        "POST {path} HTTP/1.1\r\nHost: {host_header}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    );
    stream
        .write_all(header.as_bytes())
        .and_then(|()| stream.write_all(&payload))
        .and_then(|()| stream.flush())
        .map_err(|e| format!("write POST {url}: {e}"))?;

    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    reader
        .read_line(&mut status_line)
        .map_err(|e| format!("read POST status: {e}"))?;
    let ok = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .is_some_and(|code| (200..300).contains(&code));
    if !ok {
        return Err(format!("HTTP POST {url} failed: {}", status_line.trim()));
    }
    Ok(())
}

/// Evaluates a single `TelemetryLedConfig` against a JSON frame.
pub fn eval_telemetry_led(
    rule: &TelemetryLedConfig,
    frame: &Value,
    active_field: Option<&str>,
) -> u32 {
    if let Some(af) = active_field {
        if lookup_bool(frame, af) == Some(false) {
            return rule.off;
        }
    }
    if lookup_scalar_string(frame, &rule.field).as_deref() == Some(rule.equals.as_str()) {
        rule.on
    } else {
        rule.off
    }
}

fn run_sse_loop(
    cfg: &TelemetryConfig,
    latest: &Arc<RwLock<Option<CachedFrame>>>,
    led_rules: &[TelemetryLedConfig],
    socket_path: &PathBuf,
    stop: &AtomicBool,
    profile_active: &AtomicBool,
    verbose: bool,
) {
    let want_event = cfg.event.as_deref().unwrap_or("message");
    let client = CpitClient::new(socket_path);
    let mut last_led_vals: Vec<Option<u32>> = vec![None; led_rules.len()];
    let mut logged_disconnected = false;

    while !stop.load(Ordering::Relaxed) {
        match connect_sse(&cfg.url, Duration::from_secs(2)) {
            Ok(mut reader) => {
                eprintln!("[cpit-hud] telemetry connected to {}", cfg.url);
                logged_disconnected = false;
                let mut cur_event = String::from("message");
                let mut data_buf = String::new();
                let mut line = String::new();

                while !stop.load(Ordering::Relaxed) {
                    line.clear();
                    match reader.read_line(&mut line) {
                        Ok(0) => break,
                        Ok(_) => {
                            let trimmed = line.trim_end_matches(['\r', '\n']);
                            if trimmed.is_empty() {
                                if !data_buf.is_empty() && cur_event == want_event {
                                    if let Ok(val) = serde_json::from_str::<Value>(&data_buf) {
                                        if val.is_object() {
                                            if !led_rules.is_empty() {
                                                if profile_active.load(Ordering::Relaxed) {
                                                    for (i, rule) in led_rules.iter().enumerate() {
                                                        let desired = eval_telemetry_led(
                                                            rule,
                                                            &val,
                                                            cfg.active_field.as_deref(),
                                                        );
                                                        if last_led_vals[i] != Some(desired)
                                                            && client
                                                                .led_set(
                                                                    &rule.target,
                                                                    desired,
                                                                    None,
                                                                )
                                                                .is_ok()
                                                        {
                                                            last_led_vals[i] = Some(desired);
                                                        }
                                                    }
                                                } else {
                                                    for (i, rule) in led_rules.iter().enumerate() {
                                                        if last_led_vals[i].take().is_some() {
                                                            let _ = client.led_clear(&rule.target);
                                                        }
                                                    }
                                                }
                                            }
                                            if let Ok(mut guard) = latest.write() {
                                                *guard = Some(CachedFrame {
                                                    json: val,
                                                    received_at: Instant::now(),
                                                });
                                            }
                                        }
                                    }
                                }
                                cur_event.clear();
                                cur_event.push_str("message");
                                data_buf.clear();
                            } else if let Some(ev) = trimmed.strip_prefix("event:") {
                                cur_event.clear();
                                cur_event.push_str(ev.trim());
                            } else if let Some(data) = trimmed.strip_prefix("data:") {
                                if !data_buf.is_empty() {
                                    data_buf.push('\n');
                                }
                                data_buf.push_str(data.trim_start());
                            }
                        }
                        Err(e)
                            if e.kind() == io::ErrorKind::WouldBlock
                                || e.kind() == io::ErrorKind::TimedOut =>
                        {
                            continue;
                        }
                        Err(e) => {
                            if verbose {
                                eprintln!("[cpit-hud] telemetry stream closed: {e}");
                            }
                            break;
                        }
                    }
                }
            }
            Err(e) => {
                if !logged_disconnected {
                    eprintln!(
                        "[cpit-hud] telemetry '{}' unavailable ({e}); using OCR fallback until connected",
                        cfg.url
                    );
                    logged_disconnected = true;
                }
            }
        }

        // Sleep up to 1s in 100ms chunks so shutdown is responsive.
        for _ in 0..10 {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    for (i, rule) in led_rules.iter().enumerate() {
        if last_led_vals[i].is_some() {
            let _ = client.led_clear(&rule.target);
        }
    }
}

/// Parses `http://<host>[:<port>][<path>]` into `(host_port, host_header, path)`.
pub fn parse_http_url(url: &str) -> Result<(String, String, String), String> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| format!("unsupported telemetry URL '{url}': expected http://"))?;
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.is_empty() {
        return Err(format!("missing host in telemetry URL '{url}'"));
    }
    let host_port = if authority.contains(':') {
        authority.to_string()
    } else {
        format!("{authority}:80")
    };
    Ok((host_port, authority.to_string(), path.to_string()))
}

enum SseBodyReader {
    Plain(BufReader<TcpStream>),
    Chunked(BufReader<ChunkedReader<BufReader<TcpStream>>>),
}

impl SseBodyReader {
    fn read_line(&mut self, buf: &mut String) -> io::Result<usize> {
        match self {
            Self::Plain(r) => r.read_line(buf),
            Self::Chunked(r) => r.read_line(buf),
        }
    }
}

fn connect_sse(url: &str, read_timeout: Duration) -> Result<SseBodyReader, String> {
    let (host_port, host_header, path) = parse_http_url(url)?;
    let mut stream =
        TcpStream::connect(&host_port).map_err(|e| format!("connect {host_port}: {e}"))?;
    stream
        .set_read_timeout(Some(read_timeout))
        .map_err(|e| format!("set_read_timeout: {e}"))?;
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .map_err(|e| format!("set_write_timeout: {e}"))?;

    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {host_header}\r\nAccept: text/event-stream\r\nConnection: keep-alive\r\n\r\n"
    );
    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("write request: {e}"))?;
    stream.flush().map_err(|e| format!("flush request: {e}"))?;

    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    reader
        .read_line(&mut status_line)
        .map_err(|e| format!("read status line: {e}"))?;
    if !status_line.contains(" 200 ") && !status_line.ends_with(" 200\r\n") {
        return Err(format!("HTTP error: {}", status_line.trim()));
    }

    let mut chunked = false;
    let mut hdr = String::new();
    loop {
        hdr.clear();
        let n = reader
            .read_line(&mut hdr)
            .map_err(|e| format!("read header: {e}"))?;
        if n == 0 || hdr == "\r\n" || hdr == "\n" {
            break;
        }
        let lower = hdr.to_ascii_lowercase();
        if lower.starts_with("transfer-encoding:") && lower.contains("chunked") {
            chunked = true;
        }
    }

    if chunked {
        Ok(SseBodyReader::Chunked(BufReader::new(ChunkedReader::new(
            reader,
        ))))
    } else {
        Ok(SseBodyReader::Plain(reader))
    }
}

/// Minimal HTTP/1.1 chunked transfer-encoding decoder wrapping a `BufRead`.
struct ChunkedReader<R: BufRead> {
    inner: R,
    remaining: usize,
    eof: bool,
}

impl<R: BufRead> ChunkedReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            remaining: 0,
            eof: false,
        }
    }

    fn read_next_chunk_size(&mut self) -> io::Result<usize> {
        let mut line = String::new();
        loop {
            line.clear();
            let n = self.inner.read_line(&mut line)?;
            if n == 0 {
                self.eof = true;
                return Ok(0);
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let hex = trimmed.split(';').next().unwrap_or(trimmed).trim();
            let size = usize::from_str_radix(hex, 16)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
            if size == 0 {
                self.eof = true;
            }
            return Ok(size);
        }
    }
}

impl<R: BufRead> Read for ChunkedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.eof {
            return Ok(0);
        }
        if self.remaining == 0 {
            self.remaining = self.read_next_chunk_size()?;
            if self.remaining == 0 {
                return Ok(0);
            }
        }
        let to_read = buf.len().min(self.remaining);
        let n = self.inner.read(&mut buf[..to_read])?;
        self.remaining -= n;
        Ok(n)
    }
}

/// Resolves a dot-separated JSON field path (e.g. `"world.y"`, `"att.vs"`, `"agl"`).
pub fn lookup_path<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cur = root;
    for part in path.split('.') {
        cur = cur.get(part)?;
    }
    Some(cur)
}

/// Resolves a dot-separated JSON field as a finite `f32`.
pub fn lookup_f32(root: &Value, path: &str) -> Option<f32> {
    let v = lookup_path(root, path)?.as_f64()? as f32;
    v.is_finite().then_some(v)
}

/// Resolves a dot-separated JSON field as a `bool`.
pub fn lookup_bool(root: &Value, path: &str) -> Option<bool> {
    lookup_path(root, path)?.as_bool()
}

/// Resolves a dot-separated JSON scalar (string, integer, float, or bool) as a `String`.
pub fn lookup_scalar_string(root: &Value, path: &str) -> Option<String> {
    match lookup_path(root, path)? {
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Resolves `field / max_field` (or raw `field` if `max_field` is `None`) as a finite `f32`.
pub fn lookup_ratio(root: &Value, field: &str, max_field: Option<&str>) -> Option<f32> {
    let val = lookup_f32(root, field)?;
    match max_field {
        Some(mf) => {
            let max = lookup_f32(root, mf)?;
            if max > 0.0 {
                Some((val / max).clamp(0.0, 1.0))
            } else {
                None
            }
        }
        None => Some(val),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn parses_http_urls() {
        assert_eq!(
            parse_http_url("http://127.0.0.1:5005/stream").unwrap(),
            (
                "127.0.0.1:5005".into(),
                "127.0.0.1:5005".into(),
                "/stream".into()
            )
        );
        assert_eq!(
            parse_http_url("http://localhost/events").unwrap(),
            ("localhost:80".into(), "localhost".into(), "/events".into())
        );
        assert!(parse_http_url("https://localhost:5005/stream").is_err());
    }

    #[test]
    fn dot_path_lookup_reads_nested_numbers_and_booleans() {
        let v: Value = serde_json::json!({
            "agl": 243.5,
            "world": { "y": 244.7 },
            "att": { "vs": -45.94 },
            "missionRunning": true
        });
        assert_eq!(lookup_f32(&v, "agl"), Some(243.5));
        assert_eq!(lookup_f32(&v, "world.y"), Some(244.7));
        assert_eq!(lookup_f32(&v, "att.vs"), Some(-45.94));
        assert_eq!(lookup_f32(&v, "world.missing"), None);
        assert_eq!(lookup_bool(&v, "missionRunning"), Some(true));
    }

    #[test]
    fn chunked_reader_decodes_sse_chunks() {
        let raw = b"11\r\ndata: {\"agl\":12}\n\r\n1\r\n\n\r\n0\r\n\r\n";
        let mut r = ChunkedReader::new(BufReader::new(Cursor::new(&raw[..])));
        let mut out = String::new();
        r.read_to_string(&mut out).unwrap();
        assert_eq!(out, "data: {\"agl\":12}\n\n");
    }

    #[test]
    fn telemetry_store_handles_fresh_inactive_and_missing_fields() {
        let active_store = TelemetryStore::from_value_for_test(
            serde_json::json!({
                "world": { "y": 15.2 },
                "att": { "vs": -1.5 },
                "agl": 14.8
            }),
            Some("missionRunning".into()),
            1000,
        );
        assert_eq!(
            active_store.read_fields("world.y", Some("att.vs"), Some("agl")),
            TelemetryRead::Fresh {
                value: Some(15.2),
                rate: Some(-1.5),
                monitor: Some(14.8),
            }
        );

        let menu_store = TelemetryStore::from_value_for_test(
            serde_json::json!({ "missionRunning": false, "ping": true }),
            Some("missionRunning".into()),
            1000,
        );
        assert_eq!(
            menu_store.read_fields("world.y", Some("att.vs"), Some("agl")),
            TelemetryRead::Inactive
        );
    }

    #[test]
    fn eval_telemetry_led_matches_value_and_respects_active_field() {
        let rule = TelemetryLedConfig {
            target: "orion2.a-a".into(),
            field: "combatMode".into(),
            equals: "aa".into(),
            on: 1,
            off: 0,
        };
        assert_eq!(
            eval_telemetry_led(
                &rule,
                &serde_json::json!({ "combatMode": "aa" }),
                Some("missionRunning")
            ),
            1
        );
        assert_eq!(
            eval_telemetry_led(
                &rule,
                &serde_json::json!({ "combatMode": "ag" }),
                Some("missionRunning")
            ),
            0
        );
        assert_eq!(
            eval_telemetry_led(
                &rule,
                &serde_json::json!({ "combatMode": "aa", "missionRunning": false }),
                Some("missionRunning")
            ),
            0
        );
    }

    #[test]
    fn select_http_command_bodies_toggles_when_telemetry_matches() {
        let rule = HttpCommandConfig {
            url: "http://127.0.0.1:5005/command".into(),
            body: None,
            bodies: vec![
                serde_json::json!({ "cmd": "combat-mode.set", "group": "aa" }),
                serde_json::json!({ "cmd": "tgt.hud", "on": true }),
            ],
            toggle_field: Some("combatMode".into()),
            toggle_when_equals: Some("aa".into()),
            toggle_body: None,
            toggle_bodies: vec![
                serde_json::json!({ "cmd": "combat-mode.set", "group": "all" }),
                serde_json::json!({ "cmd": "tgt.hud", "on": false }),
            ],
        };
        let store_all = TelemetryStore::from_value_for_test(
            serde_json::json!({ "combatMode": "all" }),
            None,
            1000,
        );
        let store_aa = TelemetryStore::from_value_for_test(
            serde_json::json!({ "combatMode": "aa" }),
            None,
            1000,
        );
        assert_eq!(
            select_http_command_bodies(&rule, Some(&store_all)),
            rule.bodies
        );
        assert_eq!(
            select_http_command_bodies(&rule, Some(&store_aa)),
            rule.toggle_bodies
        );
    }
}
