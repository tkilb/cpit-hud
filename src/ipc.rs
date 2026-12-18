//! Direct Unix domain socket client for CPit's companion IPC wire protocol.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub const MAX_FRAME_BYTES: usize = 64 * 1024;
pub const EXPECTED_PROTOCOL_VERSION: u32 = 1;

pub fn default_socket_path() -> PathBuf {
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir).join("cpit.sock");
        }
    }
    std::env::temp_dir().join("cpit.sock")
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum IpcRequest {
    Hello,
    Watch,
    Tap {
        target: String,
        duration_ms: u32,
    },
    Hold {
        target: String,
        active: bool,
    },
    AxisOffset {
        target: String,
        offset: f32,
        ttl_ms: u32,
    },
    GetAxis {
        target: String,
    },
    LedSet {
        target: String,
        value: u32,
        #[serde(skip_serializing_if = "Option::is_none")]
        ttl_ms: Option<u32>,
    },
    LedClear {
        target: String,
    },
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum IpcResponse {
    Hello {
        protocol_version: u32,
        version: String,
    },
    Ok {},
    AxisValue {
        value: f32,
    },
    Error {
        message: String,
    },
    #[serde(other)]
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum TelemetryEvent {
    Snapshot,
    ProfileChanged {
        name: String,
    },
    ToggleChanged {
        name: String,
        active: bool,
    },
    LayerChanged {
        name: String,
        active: bool,
    },
    Signal {
        name: String,
        active: bool,
    },
    DeviceGrabChanged {
        device_id: String,
        grabbed: bool,
    },
    DevicesSynced,
    #[serde(other)]
    Other,
}

#[derive(Clone, Debug, Deserialize)]
pub struct TelemetrySnapshot {
    pub profile: String,
    #[serde(default)]
    pub last_event: Option<TelemetryEvent>,
}

pub fn write_frame<W: Write, T: Serialize>(writer: &mut W, msg: &T) -> io::Result<()> {
    let payload = serde_json::to_vec(msg)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    if payload.len() > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "IPC frame exceeds maximum size",
        ));
    }
    let len_be = (payload.len() as u32).to_be_bytes();
    writer.write_all(&len_be)?;
    writer.write_all(&payload)?;
    writer.flush()
}

pub fn read_frame<R: Read, T: for<'de> Deserialize<'de>>(reader: &mut R) -> io::Result<T> {
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf)?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid IPC frame length: {len}"),
        ));
    }
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload)?;
    serde_json::from_slice(&payload)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))
}

pub struct CpitClient {
    socket_path: PathBuf,
}

impl CpitClient {
    pub fn new(socket_path: impl AsRef<Path>) -> Self {
        Self {
            socket_path: socket_path.as_ref().to_path_buf(),
        }
    }

    pub fn send(&self, req: &IpcRequest) -> io::Result<IpcResponse> {
        let mut stream = UnixStream::connect(&self.socket_path)?;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        stream.set_write_timeout(Some(Duration::from_secs(2)))?;
        write_frame(&mut stream, req)?;
        read_frame(&mut stream)
    }

    pub fn hello(&self) -> Result<(u32, String), String> {
        match self.send(&IpcRequest::Hello) {
            Ok(IpcResponse::Hello {
                protocol_version,
                version,
            }) => Ok((protocol_version, version)),
            Ok(IpcResponse::Error { message }) => Err(message),
            Ok(other) => Err(format!("unexpected hello response: {other:?}")),
            Err(e) => Err(format!(
                "failed to reach cpit daemon at '{}': {e}",
                self.socket_path.display()
            )),
        }
    }

    pub fn connect_watch(&self) -> io::Result<UnixStream> {
        let mut stream = UnixStream::connect(&self.socket_path)?;
        stream.set_write_timeout(Some(Duration::from_secs(2)))?;
        write_frame(&mut stream, &IpcRequest::Watch)?;
        stream.set_read_timeout(None)?;
        Ok(stream)
    }

    pub fn tap(&self, target: &str, duration_ms: u32) -> Result<(), String> {
        match self.send(&IpcRequest::Tap {
            target: target.to_string(),
            duration_ms,
        }) {
            Ok(IpcResponse::Ok { .. }) => Ok(()),
            Ok(IpcResponse::Error { message }) => Err(message),
            Ok(other) => Err(format!("unexpected tap response: {other:?}")),
            Err(e) => Err(e.to_string()),
        }
    }

    pub fn hold(&self, target: &str, active: bool) -> Result<(), String> {
        match self.send(&IpcRequest::Hold {
            target: target.to_string(),
            active,
        }) {
            Ok(IpcResponse::Ok { .. }) => Ok(()),
            Ok(IpcResponse::Error { message }) => Err(message),
            Ok(other) => Err(format!("unexpected hold response: {other:?}")),
            Err(e) => Err(e.to_string()),
        }
    }

    pub fn axis_offset(&self, target: &str, offset: f32, ttl_ms: u32) -> Result<(), String> {
        match self.send(&IpcRequest::AxisOffset {
            target: target.to_string(),
            offset,
            ttl_ms,
        }) {
            Ok(IpcResponse::Ok { .. }) => Ok(()),
            Ok(IpcResponse::Error { message }) => Err(message),
            Ok(other) => Err(format!("unexpected axis_offset response: {other:?}")),
            Err(e) => Err(e.to_string()),
        }
    }

    pub fn get_axis(&self, target: &str) -> Result<f32, String> {
        match self.send(&IpcRequest::GetAxis {
            target: target.to_string(),
        }) {
            Ok(IpcResponse::AxisValue { value }) => Ok(value),
            Ok(IpcResponse::Error { message }) => Err(message),
            Ok(other) => Err(format!("unexpected get_axis response: {other:?}")),
            Err(e) => Err(e.to_string()),
        }
    }

    pub fn led_set(&self, target: &str, value: u32, ttl_ms: Option<u32>) -> Result<(), String> {
        match self.send(&IpcRequest::LedSet {
            target: target.to_string(),
            value,
            ttl_ms,
        }) {
            Ok(IpcResponse::Ok { .. }) => Ok(()),
            Ok(IpcResponse::Error { message }) => Err(message),
            Ok(other) => Err(format!("unexpected led_set response: {other:?}")),
            Err(e) => Err(e.to_string()),
        }
    }

    pub fn led_clear(&self, target: &str) -> Result<(), String> {
        match self.send(&IpcRequest::LedClear {
            target: target.to_string(),
        }) {
            Ok(IpcResponse::Ok { .. }) => Ok(()),
            Ok(IpcResponse::Error { message }) => Err(message),
            Ok(other) => Err(format!("unexpected led_clear response: {other:?}")),
            Err(e) => Err(e.to_string()),
        }
    }
}
