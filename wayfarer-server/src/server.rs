//! The listener and the worker pool: one thread accepts connections and
//! hands them to `threads` workers through a bounded queue; each worker reads
//! one request, answers it and closes the connection.

use std::io::{BufReader, BufWriter, Read};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::json;

use crate::App;
use crate::http::{self, Limits, Response};

/// How long a worker waits for a client to send its request, and for it to
/// take the response.
const IO_TIMEOUT: Duration = Duration::from_secs(10);

/// Connections waiting for a worker, per worker; beyond that the server
/// answers 503 at once.
const QUEUE_PER_WORKER: usize = 16;

/// Where and how the server listens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConfig {
    /// The address to listen on (port 0: any free port).
    pub bind: SocketAddr,
    /// Worker threads: requests answered at once, and the query workers
    /// they run on ([`App::with_query_workers`]).
    pub threads: usize,
    pub limits: Limits,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind: SocketAddr::from(([127, 0, 0, 1], 5000)),
            threads: std::thread::available_parallelism().map_or(4, usize::from),
            limits: Limits::default(),
        }
    }
}

/// A bound server, not yet answering.
pub struct Server {
    listener: TcpListener,
    app: Arc<App>,
    config: ServerConfig,
}

impl Server {
    /// Binds `config.bind` for `app`.
    pub fn bind(app: App, config: ServerConfig) -> std::io::Result<Self> {
        let app = app.with_query_workers(config.threads)?;
        let listener = TcpListener::bind(config.bind)?;
        Ok(Self {
            listener,
            app: Arc::new(app),
            config,
        })
    }

    /// Binds the first address `address` resolves to.
    pub fn bind_to(
        app: App,
        address: impl ToSocketAddrs,
        config: ServerConfig,
    ) -> std::io::Result<Self> {
        let bind = address
            .to_socket_addrs()?
            .next()
            .ok_or_else(|| std::io::Error::other("the address resolves to nothing"))?;
        Self::bind(app, ServerConfig { bind, ..config })
    }

    /// The address it listens on (with the port chosen for port 0).
    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// Answers requests until the process ends.
    pub fn run(self) {
        let stop = Arc::new(AtomicBool::new(false));
        let workers = self.start_workers();
        accept_loop(&self.listener, &workers.0, &stop);
    }

    /// Answers requests on background threads until
    /// [`RunningServer::shutdown`].
    pub fn spawn(self) -> std::io::Result<RunningServer> {
        let address = self.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let (sender, handles) = self.start_workers();
        let app = Arc::clone(&self.app);
        let accept_stop = Arc::clone(&stop);
        let listener = self.listener;
        let acceptor = std::thread::Builder::new()
            .name("wayfarer-accept".into())
            .spawn(move || {
                accept_loop(&listener, &sender, &accept_stop);
                // Dropping the sender ends the workers once the queue drains.
            })?;
        Ok(RunningServer {
            address,
            stop,
            app,
            acceptor: Some(acceptor),
            workers: handles,
        })
    }

    fn start_workers(&self) -> (SyncSender<TcpStream>, Vec<JoinHandle<()>>) {
        let threads = self.config.threads.max(1);
        let (sender, receiver) = sync_channel::<TcpStream>(threads * QUEUE_PER_WORKER);
        let receiver = Arc::new(Mutex::new(receiver));
        let handles = (0..threads)
            .map(|index| {
                let receiver = Arc::clone(&receiver);
                let app = Arc::clone(&self.app);
                let limits = self.config.limits;
                std::thread::Builder::new()
                    .name(format!("wayfarer-worker-{index}"))
                    .spawn(move || worker(&receiver, &app, &limits))
                    .expect("spawn a worker thread")
            })
            .collect();
        (sender, handles)
    }
}

fn accept_loop(listener: &TcpListener, sender: &SyncSender<TcpStream>, stop: &AtomicBool) {
    for stream in listener.incoming() {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let Ok(stream) = stream else {
            continue;
        };
        match sender.try_send(stream) {
            Ok(()) => {}
            Err(TrySendError::Full(stream)) => {
                let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
                let response = error_response(503, "busy", "every worker is busy; try again");
                let _ = http::write_response(&mut &stream, &response, false);
            }
            Err(TrySendError::Disconnected(_)) => break,
        }
    }
}

fn worker(receiver: &Mutex<Receiver<TcpStream>>, app: &App, limits: &Limits) {
    loop {
        let stream = {
            let Ok(receiver) = receiver.lock() else {
                return;
            };
            match receiver.recv() {
                Ok(stream) => stream,
                Err(_) => return,
            }
        };
        serve(stream, app, limits);
    }
}

/// Reads one request from `stream`, answers it and closes it.
fn serve(stream: TcpStream, app: &App, limits: &Limits) {
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_nodelay(true);
    let mut reader = BufReader::new(&stream);
    let mut interim = &stream;
    let request = http::read_request(&mut reader, &mut interim, limits);
    let mut writer = BufWriter::new(&stream);
    let (response, head) = match request {
        Ok(request) => {
            let head = request.method == "HEAD";
            let response =
                catch_unwind(AssertUnwindSafe(|| app.handle(&request))).unwrap_or_else(|panic| {
                    let message = panic
                        .downcast_ref::<&str>()
                        .map(|text| text.to_string())
                        .or_else(|| panic.downcast_ref::<String>().cloned())
                        .unwrap_or_else(|| "panic".into());
                    error_response(500, "internal", message)
                });
            (response, head)
        }
        Err(error) => match error.status() {
            Some(status) => {
                let response = error_response(status, "bad_request", error.message());
                let _ = http::write_response(&mut writer, &response, false);
                drop(writer);
                drop(reader);
                close_unread(&stream);
                return;
            }
            None => return,
        },
    };
    let _ = http::write_response(&mut writer, &response, head);
    drop(writer);
    let _ = stream.shutdown(std::net::Shutdown::Both);
}

/// Closes a connection whose request was refused before it was read in
/// full (a body over the limit, a malformed head). Closing a socket with
/// unread input resets the connection, and on Windows the client then loses
/// the answer it was sent: so this ends the sending side, then reads and
/// drops what the client still sends, for at most a second and 1 MiB.
fn close_unread(stream: &TcpStream) {
    const LINGER: Duration = Duration::from_secs(1);
    const MAX_DRAIN: usize = 1 << 20;
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
    let started = Instant::now();
    let mut buffer = [0u8; 8192];
    let mut drained = 0;
    let mut stream = stream;
    while started.elapsed() < LINGER && drained < MAX_DRAIN {
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => drained += read,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::Interrupted
                ) => {}
            Err(_) => break,
        }
    }
    let _ = stream.shutdown(std::net::Shutdown::Both);
}

fn error_response(status: u16, code: &str, message: impl Into<String>) -> Response {
    Response::json(
        status,
        serde_json::to_vec(&json!({ "code": code, "message": message.into() })).unwrap_or_default(),
    )
}

/// A server answering on background threads.
pub struct RunningServer {
    address: SocketAddr,
    stop: Arc<AtomicBool>,
    app: Arc<App>,
    acceptor: Option<JoinHandle<()>>,
    workers: Vec<JoinHandle<()>>,
}

impl RunningServer {
    /// The address it listens on.
    pub fn local_addr(&self) -> SocketAddr {
        self.address
    }

    /// Stops accepting, cancels the requests in flight, and waits for the
    /// workers to finish.
    pub fn shutdown(mut self) {
        self.stop_threads();
    }

    fn stop_threads(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.app.cancel_all();
        // Wake the acceptor blocked in `accept` (an unspecified address is
        // reached on loopback).
        let mut wake = self.address;
        if wake.ip().is_unspecified() {
            wake.set_ip(match wake {
                SocketAddr::V4(_) => std::net::Ipv4Addr::LOCALHOST.into(),
                SocketAddr::V6(_) => std::net::Ipv6Addr::LOCALHOST.into(),
            });
        }
        let _ = TcpStream::connect_timeout(&wake, Duration::from_secs(1));
        if let Some(acceptor) = self.acceptor.take() {
            let _ = acceptor.join();
        }
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.stop_threads();
    }
}
