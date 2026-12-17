//! Connections to a port a workload serves (service jobs).
//!
//! A sandbox has no network interface besides loopback (or only a route to the egress
//! proxy), so nothing outside it can connect to a server it runs, and the agent publishes
//! no ports. Instead each connection runs a small relay *inside* the sandbox with
//! `docker exec`: as the sandbox user, under the same limits, it connects to the port on
//! the sandbox's loopback and copies bytes between that socket and its stdin/stdout, which
//! the agent attaches to. The relay first writes one status line: `OK` once connected, or
//! `ERR <reason>` (nothing listens yet). Every standard worker image has Python.

use crate::{ExecError, SANDBOX_USER, Sandbox};
use bollard::container::LogOutput;
use bollard::exec::{CreateExecOptions, StartExecOptions, StartExecResults};
use futures::{Stream, StreamExt};
use std::pin::Pin;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};

/// The relay. Connects to 127.0.0.1 (then ::1) on argv[1]; with argv[2] == "probe" it only
/// reports whether that works. After the client's side ends it shuts down the socket's
/// write side and gives the server `LINGER_S` to finish before exiting, so a server that
/// keeps idle connections open does not keep the process alive.
const RELAY_PY: &str = r#"import os, socket, sys, threading
port = int(sys.argv[1]); probe = len(sys.argv) > 2
out = sys.stdout.buffer
s = None
for host in ("127.0.0.1", "::1"):
    try:
        s = socket.create_connection((host, port), timeout=5); break
    except OSError as e:
        err = e
if s is None:
    out.write(("ERR %s\n" % err).encode()[:300]); out.flush(); sys.exit(1)
out.write(b"OK\n"); out.flush()
if probe:
    s.close(); sys.exit(0)
s.settimeout(None)
s.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
def up():
    while True:
        b = os.read(0, 65536)
        if not b:
            break
        s.sendall(b)
    try:
        s.shutdown(socket.SHUT_WR)
    except OSError:
        pass
    threading.Timer(LINGER_S, lambda: os._exit(0)).start()
threading.Thread(target=up, daemon=True).start()
while True:
    try:
        b = s.recv(65536)
    except OSError:
        break
    if not b:
        break
    out.write(b); out.flush()
os._exit(0)
"#;

/// How long the relay waits for the server after the client stopped sending.
const LINGER_S: u32 = 120;

/// A relay connected to the workload's port: bytes it read from the port, and a writer for
/// bytes to send there.
pub struct PortConnection {
    pub output: Pin<Box<dyn Stream<Item = Result<LogOutput, bollard::errors::Error>> + Send>>,
    pub input: Pin<Box<dyn AsyncWrite + Send>>,
}

/// The relay could not connect, or the engine could not start it.
#[derive(Debug, thiserror::Error)]
pub enum RelayError {
    /// Nothing accepts connections on the port (yet).
    #[error("{0}")]
    NotReady(String),
    #[error(transparent)]
    Exec(#[from] ExecError),
}

impl From<bollard::errors::Error> for RelayError {
    fn from(e: bollard::errors::Error) -> Self {
        Self::Exec(e.into())
    }
}

impl Sandbox {
    /// Connect to `port` on the loopback of the running container `id`. With `probe`, only
    /// check that something accepts connections there (the result is then of no use).
    pub async fn connect_port(
        &self,
        id: &str,
        port: u16,
        probe: bool,
    ) -> Result<PortConnection, RelayError> {
        let script = RELAY_PY.replace("LINGER_S", &LINGER_S.to_string());
        // Isolated mode: only the standard library, nothing from the working directory or
        // the job's PYTHONPATH (the workload can write files the relay would otherwise import).
        let mut cmd = vec![
            "python3".to_string(),
            "-I".into(),
            "-c".into(),
            script,
            port.to_string(),
        ];
        if probe {
            cmd.push("probe".into());
        }
        let exec = self
            .docker
            .create_exec(
                id,
                CreateExecOptions {
                    attach_stdin: Some(!probe),
                    attach_stdout: Some(true),
                    attach_stderr: Some(true),
                    tty: Some(false),
                    cmd: Some(cmd),
                    user: Some(SANDBOX_USER.to_string()),
                    working_dir: Some("/".to_string()),
                    ..Default::default()
                },
            )
            .await?;
        let StartExecResults::Attached { mut output, input } = self
            .docker
            .start_exec(
                &exec.id,
                Some(StartExecOptions {
                    detach: false,
                    tty: false,
                    output_capacity: Some(64 * 1024),
                }),
            )
            .await?
        else {
            return Err(RelayError::NotReady("the relay did not attach".into()));
        };
        // The status line. Data after it in the same frame is kept for the caller.
        let mut status = Vec::new();
        let mut rest = bytes::Bytes::new();
        let mut errors = String::new();
        while !status.contains(&b'\n') {
            match output.next().await {
                Some(Ok(LogOutput::StdOut { message }))
                | Some(Ok(LogOutput::Console { message })) => {
                    status.extend_from_slice(&message);
                    if status.len() > 4096 {
                        break;
                    }
                }
                Some(Ok(LogOutput::StdErr { message })) => {
                    errors.push_str(&String::from_utf8_lossy(&message));
                }
                Some(Ok(LogOutput::StdIn { .. })) => {}
                Some(Err(e)) => return Err(e.into()),
                None => break,
            }
        }
        if let Some(nl) = status.iter().position(|b| *b == b'\n') {
            rest = bytes::Bytes::copy_from_slice(&status[nl + 1..]);
            status.truncate(nl);
        }
        let status = String::from_utf8_lossy(&status).to_string();
        if status != "OK" {
            let reason = status
                .strip_prefix("ERR ")
                .map(str::to_owned)
                .or_else(|| {
                    let e = errors.trim();
                    (!e.is_empty()).then(|| e.chars().take(300).collect())
                })
                .unwrap_or_else(|| {
                    "the relay could not start (does the image have python3?)".into()
                });
            return Err(RelayError::NotReady(reason));
        }
        let output: Pin<Box<dyn Stream<Item = _> + Send>> = if rest.is_empty() {
            output
        } else {
            Box::pin(
                futures::stream::once(async move { Ok(LogOutput::StdOut { message: rest }) })
                    .chain(output),
            )
        };
        Ok(PortConnection { output, input })
    }
}

/// When a [`bridge`] ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Until {
    /// The server's side ends. The client may end its direction first and still read the answer.
    ServerEnds,
    /// Either side ends: it is of no use any more. The end of one direction alone does not reach
    /// the sandbox everywhere (Docker's named pipe on Windows has no half-close).
    EitherEnds,
}

/// Copy bytes between a client (`reader`/`writer`) and a relay. The client's end of input is
/// passed on (half-close); bytes the relay writes to stderr are dropped. Returns the bytes sent
/// each way.
pub async fn bridge<R, W>(
    mut reader: R,
    mut writer: W,
    conn: PortConnection,
    until: Until,
) -> std::io::Result<(u64, u64)>
where
    R: AsyncRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send,
{
    let PortConnection {
        mut output,
        mut input,
    } = conn;
    let up = async {
        let n = tokio::io::copy(&mut reader, &mut input).await;
        let _ = input.shutdown().await;
        n
    };
    let down = async {
        let mut n = 0u64;
        while let Some(item) = output.next().await {
            match item {
                Ok(LogOutput::StdOut { message }) | Ok(LogOutput::Console { message }) => {
                    writer.write_all(&message).await?;
                    n += message.len() as u64;
                }
                Ok(_) => {}
                Err(e) => return Err(std::io::Error::other(e)),
            }
        }
        let _ = writer.shutdown().await;
        Ok(n)
    };
    tokio::pin!(up);
    tokio::pin!(down);
    let mut sent = None;
    loop {
        tokio::select! {
            r = &mut up, if sent.is_none() => {
                sent = Some(r.unwrap_or(0));
                if until == Until::EitherEnds {
                    return Ok((sent.unwrap_or(0), 0));
                }
            }
            r = &mut down => return Ok((sent.unwrap_or(0), r?)),
        }
    }
}
