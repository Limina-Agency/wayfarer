//! `wayfarer-server`: serves routing packages over HTTP with Wayfarer's own
//! JSON API and a subset of OSRM's v1 API. Experimental (ROADMAP EXP-4); see
//! `docs/server.md`.

use std::net::SocketAddr;
use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;
use wayfarer_server::http::Limits;
use wayfarer_server::{App, Package, PackageSpec, Server, ServerConfig, Settings};

#[cfg(feature = "mimalloc")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// Serve wayfarer routing packages over HTTP: wayfarer's own JSON API
/// (`POST /v1/route`, ...) and a subset of OSRM's v1 API (`GET
/// /route/v1/driving/...`). Experimental.
#[derive(Debug, Parser)]
#[command(name = "wayfarer-server", version)]
struct Cli {
    /// A package to serve: `routing.mrt` (named by its file stem) or
    /// `name=routing.mrt`. Repeat for several; the first answers requests
    /// without a `/<name>` prefix.
    #[arg(long = "package", value_name = "[NAME=]PATH", required = true)]
    packages: Vec<PackageSpec>,
    /// The address to listen on. The default is this machine only; listen
    /// on other interfaces (e.g. 0.0.0.0:5000) only behind a firewall or a
    /// reverse proxy.
    #[arg(long, default_value = "127.0.0.1:5000")]
    bind: SocketAddr,
    /// Worker threads: requests answered at once (default: the number of
    /// CPUs).
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=1024))]
    threads: Option<u32>,
    /// The largest request body accepted, in bytes.
    #[arg(long, default_value_t = Limits::default().max_body_bytes)]
    max_body_bytes: usize,
    /// How long one request may compute before it is cancelled, in
    /// milliseconds (0: no limit).
    #[arg(long, default_value_t = 30_000)]
    timeout_ms: u64,
    /// Send `Access-Control-Allow-Origin: <ORIGIN>` (e.g. `*` or
    /// `http://localhost:8080`) so web pages on other origins can call the
    /// server. Off by default.
    #[arg(long, value_name = "ORIGIN")]
    cors_origin: Option<String>,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let mut packages = Vec::with_capacity(cli.packages.len());
    for spec in &cli.packages {
        match Package::open(spec.name.clone(), &spec.path) {
            Ok(package) => packages.push(package),
            Err(error) => {
                eprintln!("error: {error}");
                return ExitCode::FAILURE;
            }
        }
    }
    let settings = Settings {
        timeout: (cli.timeout_ms > 0).then(|| Duration::from_millis(cli.timeout_ms)),
        cors_origin: cli.cors_origin,
    };
    let app = match App::new(packages, settings) {
        Ok(app) => app,
        Err(error) => {
            eprintln!("error: {error}");
            return ExitCode::FAILURE;
        }
    };
    let names = app.package_names().join(", ");
    let defaults = ServerConfig::default();
    let config = ServerConfig {
        bind: cli.bind,
        threads: cli
            .threads
            .map_or(defaults.threads, |threads| threads as usize),
        limits: Limits {
            max_body_bytes: cli.max_body_bytes,
            ..defaults.limits
        },
    };
    let threads = config.threads;
    let server = match Server::bind(app, config) {
        Ok(server) => server,
        Err(error) => {
            eprintln!("error: cannot listen on {}: {error}", cli.bind);
            return ExitCode::FAILURE;
        }
    };
    let address = server.local_addr().unwrap_or(cli.bind);
    eprintln!(
        "wayfarer-server {} (experimental): serving {names} on http://{address} with {threads} \
         workers",
        env!("CARGO_PKG_VERSION")
    );
    server.run();
    ExitCode::SUCCESS
}
