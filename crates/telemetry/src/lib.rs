//! Record car data to MCAP files and serve it live over the Foxglove
//! WebSocket protocol. No ROS needed: open the file or connect from Foxglove.
//!
//! ```no_run
//! use std::time::SystemTime;
//! use telemetry::{Options, Sample, Telemetry};
//!
//! let t = Telemetry::new(Options {
//!     mcap_path: telemetry::default_mcap_path(),
//!     ws_bind: Some("127.0.0.1:8765".parse().unwrap()),
//! })?;
//! t.log_sample(&Sample {
//!     t: SystemTime::now(),
//!     module: "engine".into(),
//!     id: "engine_speed".into(),
//!     label: "Engine speed".into(),
//!     unit: "1/min".into(),
//!     value: 850.0,
//! })?;
//! t.close()?; // writes the MCAP summary; Drop does the same
//! # Ok::<(), telemetry::Error>(())
//! ```
//!
//! Topics (JSON messages with JSON schema):
//! - `/car/live/<module>/<id>`: `{ value, unit, label }`, one topic per value
//! - `/car/faults`: one message per fault, see [`Fault`]
//! - `/car/modules`: one message per ECU status, see [`ModuleStatus`]
//! - `/session`: [`SessionInfo`], logged once; WebSocket clients get it again
//!   when they subscribe
//! - `/log`: `foxglove.Log` notices
//!
//! Threading: [`Telemetry`] is `Send + Sync`; all methods take `&self` and
//! lock internally. [`Telemetry::new`] with a WebSocket address starts a tokio
//! runtime, so it must not be called from inside an async task.
//!
//! Log time of a message is the `t` of the value. Callers should log in time
//! order; Foxglove plays files back in log-time order anyway.

mod model;
pub mod payload;

use std::collections::HashMap;
use std::fs;
use std::io::BufWriter;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use foxglove::websocket::{ChannelView, Client, ServerListener};
use foxglove::{
    Context, McapWriterHandle, PartialMetadata, RawChannel, Schema, WebSocketServerHandle,
};
use serde_json::Value;

pub use model::{Fault, LogLevel, ModuleState, ModuleStatus, Sample, SessionInfo};
pub use payload::{live_topic, sanitize};

/// How often the MCAP chunk is flushed to disk while logging, so a crash
/// loses at most this much data.
const FLUSH_EVERY: Duration = Duration::from_secs(2);

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{}: {source}", path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("mcap: {0}")]
    Mcap(foxglove::FoxgloveError),
    #[error("websocket server on {addr}: {source}")]
    WebSocket {
        addr: SocketAddr,
        source: foxglove::FoxgloveError,
    },
    #[error("telemetry is closed")]
    Closed,
}

/// Where to send the data. Both `None`: everything is accepted and dropped.
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Write an MCAP file here. Parent directories are created. The file must
    /// not exist yet.
    pub mcap_path: Option<PathBuf>,
    /// Serve the Foxglove WebSocket protocol here (plain `ws://`, no TLS).
    /// Port 0 picks a free port, see [`Telemetry::ws_addr`].
    pub ws_bind: Option<SocketAddr>,
}

/// `$XDG_STATE_HOME/bmwa/drive-<unix secs>.mcap`, else
/// `~/.local/state/bmwa/drive-<unix secs>.mcap` (same folder as the CSV and
/// telegram logs of `bmwa`).
pub fn default_mcap_path() -> Option<PathBuf> {
    let set = |name: &str| {
        std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let base = set("XDG_STATE_HOME")
        .or_else(|| set("HOME").map(|h| h.join(".local/state")))
        .or_else(|| set("USERPROFILE").map(|h| h.join(".local/state")))?;
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    Some(base.join("bmwa").join(format!("drive-{secs}.mcap")))
}

/// Latest `/session` message, replayed to every WebSocket client that
/// subscribes to the topic (the protocol has no latching).
#[derive(Default)]
struct Latched(Mutex<Option<LatchedMessage>>);

struct LatchedMessage {
    channel: Arc<RawChannel>,
    bytes: Vec<u8>,
    log_time: u64,
}

struct SessionReplay(Arc<Latched>);

impl ServerListener for SessionReplay {
    fn on_subscribe(&self, client: Client, channel: ChannelView) {
        if channel.topic() != payload::TOPIC_SESSION {
            return;
        }
        let guard = lock(&self.0.0);
        if let Some(m) = guard.as_ref() {
            m.channel.log_with_meta_to_sink(
                &m.bytes,
                PartialMetadata {
                    log_time: Some(m.log_time),
                },
                client.sink_id(),
            );
        }
    }
}

struct Inner {
    ctx: Arc<Context>,
    channels: HashMap<String, Arc<RawChannel>>,
    mcap: Option<McapWriterHandle<BufWriter<fs::File>>>,
    ws: Option<WebSocketServerHandle>,
    last_flush: Instant,
    closed: bool,
}

/// Sink for car data. See the crate docs.
pub struct Telemetry {
    inner: Mutex<Inner>,
    latched: Arc<Latched>,
    mcap_path: Option<PathBuf>,
    ws_addr: Option<SocketAddr>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Telemetry {
    /// Opens the outputs. Fails when the file exists or cannot be created or
    /// the address cannot be bound.
    pub fn new(opts: Options) -> Result<Self, Error> {
        // A private context, so several `Telemetry` in one process (tests)
        // do not see each other's channels.
        let ctx = Context::new();
        let latched = Arc::new(Latched::default());

        let mcap = match &opts.mcap_path {
            Some(path) => {
                if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
                    fs::create_dir_all(dir).map_err(|source| Error::Io {
                        path: dir.to_path_buf(),
                        source,
                    })?;
                }
                let handle =
                    ctx.mcap_writer()
                        .create_new_buffered_file(path)
                        .map_err(|e| match e {
                            foxglove::FoxgloveError::IoError(source) => Error::Io {
                                path: path.clone(),
                                source,
                            },
                            other => Error::Mcap(other),
                        })?;
                Some(handle)
            }
            None => None,
        };

        let mut ws_addr = None;
        let ws = match opts.ws_bind {
            Some(addr) => {
                let handle = ctx
                    .websocket_server()
                    .name("bmwa")
                    .bind(addr.ip().to_string(), addr.port())
                    .listener(Arc::new(SessionReplay(latched.clone())))
                    .start_blocking()
                    .map_err(|source| Error::WebSocket { addr, source })?;
                ws_addr = Some(SocketAddr::new(addr.ip(), handle.port()));
                Some(handle)
            }
            None => None,
        };

        Ok(Self {
            inner: Mutex::new(Inner {
                ctx,
                channels: HashMap::new(),
                mcap,
                ws,
                last_flush: Instant::now(),
                closed: false,
            }),
            latched,
            mcap_path: opts.mcap_path,
            ws_addr,
        })
    }

    /// The MCAP file being written.
    pub fn mcap_path(&self) -> Option<&Path> {
        self.mcap_path.as_deref()
    }

    /// The address the WebSocket server listens on (with the real port when
    /// port 0 was requested).
    pub fn ws_addr(&self) -> Option<SocketAddr> {
        self.ws_addr
    }

    /// Number of connected WebSocket clients (0 without a server).
    pub fn client_count(&self) -> usize {
        lock(&self.inner)
            .ws
            .as_ref()
            .map_or(0, |ws| ws.client_count())
    }

    pub fn log_sample(&self, s: &Sample) -> Result<(), Error> {
        self.log_samples(std::slice::from_ref(s))
    }

    /// Logs several samples under one lock.
    pub fn log_samples(&self, samples: &[Sample]) -> Result<(), Error> {
        let mut inner = self.open()?;
        for s in samples {
            let topic = live_topic(&s.module, &s.id);
            let ch = inner.channel(&topic, payload::SCHEMA_LIVE, || {
                [
                    ("module", s.module.as_str()),
                    ("id", s.id.as_str()),
                    ("label", s.label.as_str()),
                    ("unit", s.unit.as_str()),
                ]
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
            })?;
            emit(&ch, &payload::live_json(s), s.t);
        }
        inner.auto_flush();
        Ok(())
    }

    pub fn log_fault(&self, f: &Fault) -> Result<(), Error> {
        let mut inner = self.open()?;
        let ch = inner.channel(
            payload::TOPIC_FAULTS,
            payload::SCHEMA_FAULT,
            Default::default,
        )?;
        emit(&ch, &payload::fault_json(f), f.t);
        inner.auto_flush();
        Ok(())
    }

    pub fn log_module(&self, m: &ModuleStatus) -> Result<(), Error> {
        let mut inner = self.open()?;
        let ch = inner.channel(
            payload::TOPIC_MODULES,
            payload::SCHEMA_MODULE,
            Default::default,
        )?;
        emit(&ch, &payload::module_json(m), m.t);
        inner.auto_flush();
        Ok(())
    }

    /// Logs the session on `/session` and stores it as MCAP metadata record
    /// `session`. Call it first. WebSocket clients that subscribe later get
    /// the latest session message replayed.
    pub fn log_session(&self, s: &SessionInfo) -> Result<(), Error> {
        let mut inner = self.open()?;
        let ch = inner.channel(
            payload::TOPIC_SESSION,
            payload::SCHEMA_SESSION,
            Default::default,
        )?;
        let value = payload::session_json(s);
        let bytes = emit(&ch, &value, s.started);
        *lock(&self.latched.0) = Some(LatchedMessage {
            channel: ch,
            bytes,
            log_time: payload::unix_nanos(s.started),
        });
        if let Some(mcap) = &inner.mcap {
            let meta = [
                ("started", payload::rfc3339(s.started)),
                ("app_version", s.app_version.clone()),
                ("vehicle", s.vehicle.clone().unwrap_or_default()),
                ("port", s.port.clone().unwrap_or_default()),
                ("sim", s.sim.to_string()),
            ];
            mcap.write_metadata(
                "session",
                meta.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
            )
            .map_err(Error::Mcap)?;
        }
        inner.auto_flush();
        Ok(())
    }

    /// Logs a text notice on `/log` (`foxglove.Log`, shows in Foxglove's Log
    /// panel).
    pub fn log_notice(&self, t: SystemTime, level: LogLevel, message: &str) -> Result<(), Error> {
        let mut inner = self.open()?;
        let ch = inner.channel(payload::TOPIC_LOG, payload::SCHEMA_LOG, Default::default)?;
        emit(&ch, &payload::log_json(t, level, message), t);
        inner.auto_flush();
        Ok(())
    }

    /// Pushes buffered MCAP data to disk.
    pub fn flush(&self) -> Result<(), Error> {
        let mut inner = self.open()?;
        inner.last_flush = Instant::now();
        match &inner.mcap {
            Some(m) => m.flush().map_err(Error::Mcap),
            None => Ok(()),
        }
    }

    /// Stops the WebSocket server and finishes the MCAP file (summary and
    /// index, so Foxglove opens it). Safe to call twice; later `log_*` calls
    /// return [`Error::Closed`]. Dropping does the same, but cannot report
    /// errors.
    pub fn close(&self) -> Result<(), Error> {
        let (ws, mcap) = {
            let mut inner = lock(&self.inner);
            if inner.closed {
                return Ok(());
            }
            inner.closed = true;
            inner.channels.clear();
            (inner.ws.take(), inner.mcap.take())
        };
        *lock(&self.latched.0) = None;
        if let Some(ws) = ws {
            ws.stop().wait_blocking();
        }
        match mcap {
            Some(m) => m.close().map(drop).map_err(Error::Mcap),
            None => Ok(()),
        }
    }

    fn open(&self) -> Result<MutexGuard<'_, Inner>, Error> {
        let inner = lock(&self.inner);
        if inner.closed {
            return Err(Error::Closed);
        }
        Ok(inner)
    }
}

impl Drop for Telemetry {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

impl std::fmt::Debug for Telemetry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Telemetry")
            .field("mcap_path", &self.mcap_path)
            .field("ws_addr", &self.ws_addr)
            .finish_non_exhaustive()
    }
}

impl Inner {
    /// Returns the channel for `topic`, registering it on first use.
    fn channel(
        &mut self,
        topic: &str,
        schema_name: &str,
        metadata: impl FnOnce() -> std::collections::BTreeMap<String, String>,
    ) -> Result<Arc<RawChannel>, Error> {
        if let Some(ch) = self.channels.get(topic) {
            return Ok(ch.clone());
        }
        let schema = Schema::new(
            schema_name,
            "jsonschema",
            serde_json::to_vec(&payload::schema_json(schema_name)).expect("schema serializes"),
        );
        let ch = self
            .ctx
            .channel_builder(topic)
            .message_encoding("json")
            .schema(schema)
            .metadata(metadata())
            .build_raw()
            .map_err(Error::Mcap)?;
        self.channels.insert(topic.to_string(), ch.clone());
        Ok(ch)
    }

    fn auto_flush(&mut self) {
        if self.last_flush.elapsed() >= FLUSH_EVERY {
            self.last_flush = Instant::now();
            if let Some(m) = &self.mcap {
                // Best effort; `close` reports real errors.
                let _ = m.flush();
            }
        }
    }
}

fn emit(ch: &RawChannel, value: &Value, t: SystemTime) -> Vec<u8> {
    let bytes = serde_json::to_vec(value).expect("json serializes");
    ch.log_with_meta(&bytes, PartialMetadata::with_log_time(t));
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(module: &str, id: &str, value: f64) -> Sample {
        Sample {
            t: SystemTime::now(),
            module: module.into(),
            id: id.into(),
            label: id.into(),
            unit: "u".into(),
            value,
        }
    }

    #[test]
    fn channels_are_registered_lazily_and_once() {
        let t = Telemetry::new(Options::default()).unwrap();
        assert!(lock(&t.inner).channels.is_empty());
        t.log_sample(&sample("Engine", "rpm", 1.0)).unwrap();
        t.log_sample(&sample("engine", "RPM", 2.0)).unwrap(); // same topic after sanitizing
        t.log_sample(&sample("engine", "speed", 3.0)).unwrap();
        let inner = lock(&t.inner);
        let mut topics: Vec<_> = inner.channels.keys().cloned().collect();
        topics.sort();
        assert_eq!(topics, ["/car/live/engine/rpm", "/car/live/engine/speed"]);
    }

    #[test]
    fn closed_rejects_and_close_is_idempotent() {
        let t = Telemetry::new(Options::default()).unwrap();
        t.close().unwrap();
        t.close().unwrap();
        assert!(matches!(
            t.log_sample(&sample("a", "b", 0.0)),
            Err(Error::Closed)
        ));
        assert!(matches!(t.flush(), Err(Error::Closed)));
    }

    #[test]
    fn existing_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.mcap");
        fs::write(&path, b"x").unwrap();
        let err = Telemetry::new(Options {
            mcap_path: Some(path),
            ws_bind: None,
        })
        .unwrap_err();
        assert!(matches!(err, Error::Io { .. }), "{err}");
    }

    #[test]
    fn default_path_shape() {
        // Only checks the shape; the env is process wide so no env changes here.
        if let Some(p) = default_mcap_path() {
            assert!(p.parent().unwrap().ends_with("bmwa"));
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            assert!(
                name.starts_with("drive-") && name.ends_with(".mcap"),
                "{name}"
            );
        }
    }
}
