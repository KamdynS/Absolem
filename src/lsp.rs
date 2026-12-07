//! A minimal Language Server Protocol client: JSON-RPC over a language
//! server's stdio.
//!
//! This is the language-server edge, the same way `git.rs` is the git
//! edge: it spawns the user's own server and owns its pipes. Everything
//! above it takes a `Resolver` instead and never sees a process.
//!
//! Only what resolution needs is implemented — `initialize`, and
//! `textDocument/definition` — but the transport is the real protocol:
//! `Content-Length` framing, request ids, notifications ignored, and
//! server-to-client requests answered with no result. Each server sits
//! in front of one tree and answers many positions, which is why this
//! exists at all: the CLI equivalent (`gopls definition`) starts a whole
//! server per position, about 1.15 s each on the machine this landed on,
//! where a warm session answers in milliseconds.
//!
//! Reads happen on a thread of their own so every wait has a deadline.
//! A server that hangs degrades the review to the syntactic tier instead
//! of hanging the review.

#![allow(
    clippy::disallowed_types,
    clippy::disallowed_methods,
    reason = "the language-server edge: runs the user's gopls and reads its pipes"
)]

use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// How long a server may take to come up and load the tree.
const INIT_TIMEOUT: Duration = Duration::from_secs(60);

/// How long one lookup may take. The first one pays for loading the
/// module; the rest are near-instant.
const QUERY_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, thiserror::Error)]
pub(crate) enum LspError {
    #[error("`{program}` is not on the PATH")]
    Missing { program: String },
    #[error("failed to start `{program}`: {message}")]
    Start { program: String, message: String },
    #[error("the language server did not answer in time")]
    TimedOut,
    #[error("the language server exited before answering")]
    Exited,
    #[error("the language server sent an unreadable message: {0}")]
    Protocol(String),
    #[error("the language server answered `{method}` with an error: {message}")]
    Refused { method: String, message: String },
    #[error("{0}")]
    Io(String),
    #[error("not a file path the protocol can address: {0}")]
    Path(String),
}

/// One definition location, as the protocol reports it: a URI, and the
/// 1-based line and UTF-16 column the definition starts at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Location {
    pub(crate) uri: String,
    pub(crate) line: u32,
    pub(crate) column: u32,
}

/// A running language server over one tree, with its stdin and a channel
/// of the messages it sent.
pub(crate) struct Server {
    child: Child,
    stdin: ChildStdin,
    inbox: Receiver<Value>,
    next_id: u64,
}

impl Server {
    /// Starts `program serve` in `root` and completes the protocol
    /// handshake. Fails with `Missing` when the program is not on the
    /// PATH, which is a fact the review reports, not an error.
    pub(crate) fn start(program: &str, root: &Path) -> Result<Self, LspError> {
        let mut child = Command::new(program)
            .arg("serve")
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => LspError::Missing {
                    program: program.to_owned(),
                },
                _ => LspError::Start {
                    program: program.to_owned(),
                    message: e.to_string(),
                },
            })?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(LspError::Start {
                program: program.to_owned(),
                message: "stdio pipes unavailable".into(),
            });
        };
        let (tx, inbox) = channel();
        std::thread::spawn(move || read_into(stdout, &tx));
        let mut server = Self {
            child,
            stdin,
            inbox,
            next_id: 1,
        };
        let root_uri = file_uri(root)?;
        server.request(
            "initialize",
            &json!({
                "processId": null,
                "rootUri": root_uri,
                "capabilities": {},
                "workspaceFolders": [{ "uri": root_uri, "name": "absolem" }],
            }),
            INIT_TIMEOUT,
        )?;
        server.notify("initialized", &json!({}))?;
        Ok(server)
    }

    /// The definition of the name at `line` and `character` in the
    /// document `uri`, as the server reports it. `line` is 1-based;
    /// `character` counts UTF-16 code units within the line, the way the
    /// protocol defines a position.
    pub(crate) fn definition(
        &mut self,
        uri: &str,
        line: u32,
        character: u64,
    ) -> Result<Option<Location>, LspError> {
        let result = self.request(
            "textDocument/definition",
            &json!({
                "textDocument": { "uri": uri },
                "position": { "line": line.saturating_sub(1), "character": character },
            }),
            QUERY_TIMEOUT,
        )?;
        Ok(first_location(&result))
    }

    fn request(
        &mut self,
        method: &str,
        params: &Value,
        timeout: Duration,
    ) -> Result<Value, LspError> {
        let id = self.next_id;
        self.next_id += 1;
        let mut message = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        self.send(&message)?;
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .ok_or(LspError::TimedOut)?;
            match self.inbox.recv_timeout(remaining) {
                Ok(reply) => {
                    if reply.get("id").and_then(Value::as_u64) == Some(id) {
                        if let Some(error) = reply.get("error") {
                            return Err(LspError::Refused {
                                method: method.to_owned(),
                                message: error.to_string(),
                            });
                        }
                        return Ok(reply.get("result").cloned().unwrap_or(Value::Null));
                    }
                    // A request from the server (capability registration,
                    // configuration) is answered with nothing: resolution
                    // needs no client-side features.
                    if let Some(reply_id) = reply.get("id")
                        && reply.get("method").is_some()
                    {
                        message =
                            json!({ "jsonrpc": "2.0", "id": reply_id, "result": Value::Null });
                        self.send(&message)?;
                    }
                    // Everything else is a notification — logs, progress.
                }
                Err(RecvTimeoutError::Timeout) => return Err(LspError::TimedOut),
                Err(RecvTimeoutError::Disconnected) => return Err(LspError::Exited),
            }
        }
    }

    fn notify(&mut self, method: &str, params: &Value) -> Result<(), LspError> {
        self.send(&json!({ "jsonrpc": "2.0", "method": method, "params": params }))
    }

    fn send(&mut self, message: &Value) -> Result<(), LspError> {
        let framed = framed(message)?;
        self.stdin
            .write_all(&framed)
            .and_then(|()| self.stdin.flush())
            .map_err(|e| LspError::Io(e.to_string()))
    }
}

impl Drop for Server {
    /// Best effort: tell the server to exit, then make sure it does. The
    /// tree it read is a scratch copy, so nothing is lost by killing it.
    fn drop(&mut self) {
        let _ = self.notify("exit", &Value::Null);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Reads framed messages until the server's stdout closes, handing each
/// to the waiting request.
fn read_into(stdout: impl Read + Send + 'static, tx: &Sender<Value>) {
    let mut reader = BufReader::new(stdout);
    while let Ok(Some(message)) = read_message(&mut reader) {
        if tx.send(message).is_err() {
            return;
        }
    }
}

/// One message with the protocol's `Content-Length` header framing.
fn framed(message: &Value) -> Result<Vec<u8>, LspError> {
    let body = serde_json::to_vec(message).map_err(|e| LspError::Protocol(e.to_string()))?;
    let mut out = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    out.extend_from_slice(&body);
    Ok(out)
}

/// The next message on `reader`, or `None` at end of stream.
fn read_message(reader: &mut impl BufRead) -> Result<Option<Value>, LspError> {
    let mut length: Option<usize> = None;
    loop {
        let mut header = Vec::new();
        let read = reader
            .read_until(b'\n', &mut header)
            .map_err(|e| LspError::Io(e.to_string()))?;
        if read == 0 {
            return Ok(None);
        }
        let line = String::from_utf8_lossy(&header);
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            break;
        }
        if let Some(value) = line.strip_prefix("Content-Length:") {
            length = Some(
                value
                    .trim()
                    .parse()
                    .map_err(|_| LspError::Protocol(format!("bad Content-Length: {line}")))?,
            );
        }
    }
    let length = length.ok_or_else(|| LspError::Protocol("message without a length".into()))?;
    let mut body = vec![0; length];
    reader
        .read_exact(&mut body)
        .map_err(|e| LspError::Io(e.to_string()))?;
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(|e| LspError::Protocol(e.to_string()))
}

/// The first location in a `textDocument/definition` result, which the
/// protocol allows to be one location, many, a `LocationLink`, or null.
fn first_location(result: &Value) -> Option<Location> {
    let location = match result {
        Value::Array(locations) => locations.first()?,
        other => other,
    };
    let start = location
        .get("targetSelectionRange")
        .or_else(|| location.get("range"))?
        .get("start")?;
    let uri = location
        .get("targetUri")
        .or_else(|| location.get("uri"))?
        .as_str()?;
    let line = u32::try_from(start.get("line")?.as_u64()? + 1).ok()?;
    let column = u32::try_from(start.get("character")?.as_u64()? + 1).ok()?;
    Some(Location {
        uri: uri.to_owned(),
        line,
        column,
    })
}

/// `file://` plus an absolute path, percent-encoded the way the
/// protocol requires.
pub(crate) fn file_uri(path: &Path) -> Result<String, LspError> {
    let Some(path) = path.to_str() else {
        return Err(LspError::Path(path.display().to_string()));
    };
    if !path.starts_with('/') {
        return Err(LspError::Path(path.to_owned()));
    }
    let mut uri = String::from("file://");
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/') {
            uri.push(char::from(byte));
        } else {
            let _ = write!(uri, "%{byte:02X}");
        }
    }
    Ok(uri)
}

/// The path a `file://` URI names, undoing `file_uri`'s encoding.
pub(crate) fn uri_path(uri: &str) -> Result<PathBuf, LspError> {
    let encoded = uri
        .strip_prefix("file://")
        .ok_or_else(|| LspError::Path(uri.to_owned()))?;
    let bytes = encoded.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = encoded
                .get(i + 1..i + 3)
                .ok_or_else(|| LspError::Path(uri.to_owned()))?;
            let byte = u8::from_str_radix(hex, 16).map_err(|_| LspError::Path(uri.to_owned()))?;
            decoded.push(byte);
            i += 3;
        } else {
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    let path = String::from_utf8(decoded).map_err(|_| LspError::Path(uri.to_owned()))?;
    Ok(PathBuf::from(path))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn framing_round_trips() {
        let message = json!({ "jsonrpc": "2.0", "id": 7, "result": { "ok": true } });
        let bytes = framed(&message).unwrap();
        assert!(bytes.starts_with(b"Content-Length: "));
        let mut reader = Cursor::new(bytes);
        assert_eq!(read_message(&mut reader).unwrap(), Some(message));
    }

    #[test]
    fn messages_in_one_stream_are_read_in_order() {
        let first = json!({ "id": 1, "result": null });
        let second = json!({ "id": 2, "result": [] });
        let mut stream = framed(&first).unwrap();
        stream.extend(framed(&second).unwrap());
        let mut reader = Cursor::new(stream);
        assert_eq!(read_message(&mut reader).unwrap(), Some(first));
        assert_eq!(read_message(&mut reader).unwrap(), Some(second));
        assert_eq!(read_message(&mut reader).unwrap(), None);
    }

    #[test]
    fn a_message_without_a_length_header_is_a_protocol_error() {
        let mut reader = Cursor::new(b"\r\n{}".to_vec());
        assert!(matches!(
            read_message(&mut reader),
            Err(LspError::Protocol(_))
        ));
    }

    #[test]
    fn definition_reads_a_location_and_a_location_link() {
        let plain = json!([{
            "uri": "file:///repo/store.go",
            "range": { "start": { "line": 2, "character": 5 }, "end": { "line": 2, "character": 9 } },
        }]);
        assert_eq!(
            first_location(&plain),
            Some(Location {
                uri: "file:///repo/store.go".into(),
                line: 3,
                column: 6,
            })
        );
        let link = json!({
            "targetUri": "file:///repo/types.go",
            "targetSelectionRange": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 4 } },
            "targetRange": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 4 } },
        });
        assert_eq!(
            first_location(&link),
            Some(Location {
                uri: "file:///repo/types.go".into(),
                line: 1,
                column: 1,
            })
        );
        assert_eq!(first_location(&json!(null)), None);
        assert_eq!(first_location(&json!([])), None);
    }

    #[test]
    fn uris_round_trip_paths_the_protocol_cannot_spell() {
        for path in [
            "/repo/pkg/client.go",
            "/repo/a dir/ünï.go",
            "/repo/100% done.go",
        ] {
            let uri = file_uri(Path::new(path)).unwrap();
            assert!(uri.starts_with("file:///repo/"));
            assert_eq!(uri_path(&uri).unwrap(), PathBuf::from(path));
        }
    }

    #[test]
    fn a_relative_path_is_not_addressable() {
        assert!(matches!(
            file_uri(Path::new("client.go")),
            Err(LspError::Path(_))
        ));
    }
}
