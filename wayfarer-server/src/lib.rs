//! `wayfarer-server`: an optional, experimental HTTP server for Wayfarer
//! routing packages (ROADMAP EXP-4).
//!
//! Wayfarer is an in-process engine; this is a thin binary anyone can run in
//! front of one or more packages, not a service. It answers
//!
//! - Wayfarer's own JSON API ([`api`]): `POST /v1/{route,matrix,nearest,
//!   trip,isochrone,match,snap}` with the request JSON the C ABI and the
//!   CLI's `--request` take, `GET /v1/info` and `GET /health`;
//! - a subset of OSRM's v1 HTTP API ([`osrm`]): `GET /route/v1`,
//!   `/table/v1`, `/nearest/v1`, `/trip/v1` and `/match/v1`, so tools that
//!   speak OSRM (the QGIS OSRM plugin, Leaflet Routing Machine) can use an
//!   offline package.
//!
//! With several packages, a path prefix picks one (`/<name>/route/v1/...`,
//! `/<name>/v1/route`); without one, the first package answers.
//!
//! [`App::handle`] maps a [`http::Request`] to a [`http::Response`] without
//! sockets; [`Server`] runs it on a listener with a pool of worker threads.
//! `docs/server.md` describes the endpoints and the OSRM compatibility.

pub mod api;
pub mod http;
pub mod osrm;
mod server;

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use wayfarer::{CancelToken, QueryPool, QueryPoolOptions, RouteCancellation, RoutingEngine};

pub use server::{RunningServer, Server, ServerConfig};

use http::{Request, Response};

/// Path segments that cannot name a package: they begin the endpoints.
const RESERVED_NAMES: [&str; 8] = [
    "v1", "health", "route", "table", "nearest", "trip", "match", "tile",
];

/// A package to serve: `name=path`, or a path (named by its file stem).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageSpec {
    pub name: String,
    pub path: PathBuf,
}

impl std::str::FromStr for PackageSpec {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let (name, path) = match text.split_once('=') {
            Some((name, path)) if valid_name(name) => (name.to_string(), PathBuf::from(path)),
            _ => {
                let path = PathBuf::from(text);
                let stem = path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .unwrap_or_default()
                    .to_string();
                (stem, path)
            }
        };
        if !valid_name(&name) {
            return Err(format!(
                "`{text}`: name the package with `name=path` (letters, digits, `-`, `_`)"
            ));
        }
        if RESERVED_NAMES.contains(&name.as_str()) {
            return Err(format!(
                "`{name}` cannot name a package (reserved: {})",
                RESERVED_NAMES.join(", ")
            ));
        }
        Ok(Self { name, path })
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// An opened package and the name requests pick it by.
pub struct Package {
    pub name: String,
    pub engine: RoutingEngine,
}

impl Package {
    /// Opens (and verifies) the package at `path`.
    pub fn open(name: impl Into<String>, path: &Path) -> Result<Self, String> {
        let engine =
            RoutingEngine::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
        Ok(Self {
            name: name.into(),
            engine,
        })
    }
}

/// How the app answers: limits, timeout and CORS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// How long one request may compute before it is cancelled (none:
    /// unbounded).
    pub timeout: Option<Duration>,
    /// The `Access-Control-Allow-Origin` value to send (none: no CORS
    /// headers, so browsers on other origins cannot read responses).
    pub cors_origin: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            timeout: Some(Duration::from_secs(30)),
            cors_origin: None,
        }
    }
}

/// The packages and settings behind the endpoints.
pub struct App {
    packages: Vec<Package>,
    settings: Settings,
    /// Cancels every request in flight when the server stops.
    shutdown: CancelToken,
    /// Where queries that search on one thread run (none: on the caller's).
    queries: Option<QueryPool>,
}

impl App {
    /// An app over `packages` (the first answers requests without a
    /// package prefix). Names must be distinct.
    pub fn new(packages: Vec<Package>, settings: Settings) -> Result<Self, String> {
        if packages.is_empty() {
            return Err("no package to serve".into());
        }
        for (index, package) in packages.iter().enumerate() {
            if packages[..index]
                .iter()
                .any(|other| other.name == package.name)
            {
                return Err(format!("two packages are named `{}`", package.name));
            }
        }
        Ok(Self {
            packages,
            settings,
            shutdown: CancelToken::new(),
            queries: None,
        })
    }

    /// Answers at most `workers` queries at once, each on a thread of its
    /// own, so that none waits for another's work. Matrices and trips keep
    /// running on every core, on the engine's matrix threads.
    pub fn with_query_workers(mut self, workers: usize) -> std::io::Result<Self> {
        let options = QueryPoolOptions::default().with_workers(workers);
        self.queries = Some(QueryPool::new(options)?);
        Ok(self)
    }

    /// Runs `query` on a query worker, unless it is a matrix or a trip.
    /// `None`: the workers are busy and their queue is full.
    fn answer<T: Send>(&self, operation: &str, query: impl FnOnce() -> T + Send) -> Option<T> {
        match &self.queries {
            Some(pool) if !matches!(operation, "matrix" | "table" | "trip") => pool.run(query).ok(),
            _ => Some(query()),
        }
    }

    /// The packages' names, the default first.
    pub fn package_names(&self) -> Vec<&str> {
        self.packages
            .iter()
            .map(|package| package.name.as_str())
            .collect()
    }

    /// Cancels every request in flight and every later one.
    pub fn cancel_all(&self) {
        self.shutdown.cancel();
    }

    /// A new request's cancellation: the shutdown token and the timeout.
    fn cancellation(&self) -> RouteCancellation {
        let cancellation = RouteCancellation::default().with_token(self.shutdown.clone());
        match self.settings.timeout {
            Some(timeout) => cancellation.with_timeout(timeout),
            None => cancellation,
        }
    }

    /// Answers one request.
    pub fn handle(&self, request: &Request) -> Response {
        let mut response = self.route(request);
        if let Some(origin) = &self.settings.cors_origin {
            response = response.with_header("Access-Control-Allow-Origin", origin.clone());
            if request.method == "OPTIONS" {
                response = response
                    .with_header("Access-Control-Allow-Methods", "GET, POST, OPTIONS")
                    .with_header("Access-Control-Allow-Headers", "Content-Type")
                    .with_header("Access-Control-Max-Age", "600");
            }
        }
        response
    }

    fn route(&self, request: &Request) -> Response {
        let method = request.method.as_str();
        let raw: Vec<&str> = request
            .path
            .trim_start_matches('/')
            .split('/')
            .filter(|segment| !segment.is_empty())
            .collect();
        let mut segments = Vec::with_capacity(raw.len());
        for segment in raw {
            match http::percent_decode(segment, false) {
                Some(segment) => segments.push(segment),
                None => return own_error(400, "invalid_argument", "the path does not decode"),
            }
        }
        // A package prefix, when the first segment names one.
        let (package, rest) = match segments.first() {
            Some(first) if !RESERVED_NAMES.contains(&first.as_str()) => {
                match self.packages.iter().find(|package| &package.name == first) {
                    Some(package) => (package, &segments[1..]),
                    None => (&self.packages[0], &segments[..]),
                }
            }
            _ => (&self.packages[0], &segments[..]),
        };
        let rest: Vec<&str> = rest.iter().map(String::as_str).collect();

        if method == "OPTIONS" {
            return Response::empty(204).with_header("Allow", "GET, HEAD, POST, OPTIONS");
        }
        let get = method == "GET" || method == "HEAD";
        match rest.as_slice() {
            [] if get => json_response(
                200,
                &json!({
                    "service": "wayfarer-server",
                    "version": env!("CARGO_PKG_VERSION"),
                    "packages": self.package_names(),
                    "endpoints": [
                        "GET /health",
                        "GET /v1/info",
                        "POST /v1/{route,matrix,nearest,trip,isochrone,match,snap}",
                        "GET /{route,table,nearest,trip,match}/v1/{profile}/{coordinates}",
                    ],
                }),
            ),
            ["health"] if get => json_response(
                200,
                &json!({ "status": "ok", "packages": self.package_names() }),
            ),
            ["v1", "info"] if get => json_response(
                200,
                &json!({
                    "name": package.name,
                    "version": env!("CARGO_PKG_VERSION"),
                    "packages": self.package_names(),
                    "package": api::package_info(package.engine.package()),
                }),
            ),
            ["v1", operation] if api::OPERATIONS.contains(operation) => {
                if method != "POST" {
                    return own_error(405, "method_not_allowed", "use POST")
                        .with_header("Allow", "POST");
                }
                let cancellation = self.cancellation();
                let answer = self.answer(operation, || {
                    api::handle(&package.engine, operation, &request.body, cancellation)
                });
                match answer {
                    Some(Ok(body)) => Response::json(200, body),
                    Some(Err(error)) => json_response(error.status, &error.body),
                    None => busy(),
                }
            }
            [service, version, profile, coordinates]
                if osrm::query::Service::is_osrm_name(service) =>
            {
                if !get {
                    return osrm_error(&osrm::OsrmError {
                        status: 405,
                        ..osrm::OsrmError::new("InvalidUrl", "use GET")
                    })
                    .with_header("Allow", "GET");
                }
                let cancellation = self.cancellation();
                let answer = self.answer(service, || {
                    osrm::handle(
                        &package.engine,
                        service,
                        version,
                        profile,
                        coordinates,
                        &request.query,
                        cancellation,
                    )
                });
                match answer {
                    Some(Ok(answer)) => {
                        let response = json_response(200, &answer.body);
                        if answer.ignored.is_empty() {
                            response
                        } else {
                            response.with_header("X-Wayfarer-Ignored", answer.ignored.join(", "))
                        }
                    }
                    Some(Err(error)) => osrm_error(&error),
                    None => busy(),
                }
            }
            [service, ..] if osrm::query::Service::is_osrm_name(service) => {
                osrm_error(&osrm::OsrmError::new(
                    "InvalidUrl",
                    "expected /{service}/v1/{profile}/{coordinates}",
                ))
            }
            _ => own_error(
                404,
                "not_found",
                format!("no endpoint {method} {}", request.path),
            ),
        }
    }
}

fn json_response(status: u16, body: &Value) -> Response {
    Response::json(status, serde_json::to_vec(body).unwrap_or_default())
}

fn own_error(status: u16, code: &str, message: impl Into<String>) -> Response {
    json_response(status, &api::ApiError::new(status, code, message).body)
}

/// As the listener answers when its own queue is full.
fn busy() -> Response {
    own_error(503, "busy", "every worker is busy; try again")
}

fn osrm_error(error: &osrm::OsrmError) -> Response {
    json_response(error.status, &error.body())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_specs_parse() {
        let spec: PackageSpec = "data/monaco.mrt".parse().unwrap();
        assert_eq!(spec.name, "monaco");
        assert_eq!(spec.path, PathBuf::from("data/monaco.mrt"));
        let spec: PackageSpec = "mc=/tmp/a=b.mrt".parse().unwrap();
        assert_eq!(
            (spec.name.as_str(), spec.path.to_str()),
            ("mc", Some("/tmp/a=b.mrt"))
        );
        // Not a name before `=`: the whole text is the path.
        let spec: PackageSpec = "./x=y/poland.mrt".parse().unwrap();
        assert_eq!(spec.name, "poland");
        assert!("route.mrt".parse::<PackageSpec>().is_err());
        assert!("v1=a.mrt".parse::<PackageSpec>().is_err());
        assert!("my package.mrt".parse::<PackageSpec>().is_err());
    }
}
