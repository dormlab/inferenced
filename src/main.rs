//! `inferenced` — inference daemon.
//!
//! A small Rust supervisor that runs Apple's `mlx_lm.server` as a managed
//! subprocess on a macOS host and proxies an OpenAI-compatible HTTP API
//! to it from a configurable bind address with source-CIDR filtering.
//!
//! Why this exists: `mlx_lm.server` itself is great — it speaks OpenAI's
//! `/v1/*` and uses Apple's MLX framework for actual GPU-accelerated
//! inference on Apple Silicon. But it has no auth, no Prometheus metrics,
//! no graceful supervision, and no Tailscale awareness. We wrap it.
//!
//! Architecture:
//!
//!     [client]
//!        │  HTTP, source-CIDR filtered (Tailscale-only by default)
//!        ▼
//!     [inferenced: axum on 0.0.0.0:11434]
//!        │  HTTP proxy (streaming SSE intact)
//!        ▼
//!     [mlx_lm.server: 127.0.0.1:<backend_port>]
//!        │
//!        ▼
//!     [Apple Silicon GPU via Metal]

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{HeaderName, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use clap::Parser;
use prometheus::{Encoder, IntCounterVec, Opts, Registry, TextEncoder};
use tokio::signal;
use tower_http::trace::TraceLayer;
use tracing::{error, info, warn};

mod admin;
mod supervisor;

use supervisor::Supervisor;

#[derive(Parser, Debug, Clone)]
#[command(version, about, long_about = None)]
struct Args {
    /// Public bind address.
    #[arg(long, env = "INFERENCED_BIND", default_value = "0.0.0.0:11434")]
    bind: SocketAddr,

    /// HuggingFace model ID for `mlx_lm.server`. Loaded lazily on first
    /// inference request.
    #[arg(
        long,
        env = "INFERENCED_MODEL",
        default_value = "mlx-community/Qwen2.5-3B-Instruct-4bit"
    )]
    model: String,

    /// Path to the `mlx_lm.server` executable.
    #[arg(
        long,
        env = "INFERENCED_MLX_LM_SERVER",
        default_value = "/opt/homebrew/bin/mlx_lm.server"
    )]
    mlx_lm_server: String,

    /// Loopback port the supervised `mlx_lm.server` should bind to.
    #[arg(long, env = "INFERENCED_BACKEND_PORT", default_value_t = 18080)]
    backend_port: u16,

    /// Comma-separated CIDRs allowed to reach the daemon. Defaults to
    /// the Tailscale IPv4 + IPv6 ranges plus loopback. Pass
    /// `0.0.0.0/0,::/0` to disable filtering.
    #[arg(
        long,
        env = "INFERENCED_ALLOW_CIDRS",
        default_value = "100.64.0.0/10,fd7a:115c:a1e0::/48,127.0.0.0/8,::1/128"
    )]
    allow_cidrs: String,
}

#[derive(Clone)]
pub(crate) struct AppState {
    pub backend: Arc<reqwest::Client>,
    pub backend_url: String,
    pub registry: Arc<Registry>,
    pub request_counter: IntCounterVec,
    pub allow: Arc<Vec<cidr::Cidr>>,
    pub supervisor: Supervisor,
}

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "inferenced=info,tower_http=warn".into()),
        )
        .compact()
        .init();

    let args = Args::parse();
    info!(
        bind = %args.bind,
        model = %args.model,
        backend_port = args.backend_port,
        "starting inferenced"
    );

    let supervisor = Supervisor::new(
        args.mlx_lm_server.clone(),
        args.model.clone(),
        args.backend_port,
    );
    supervisor.spawn().await?;

    let backend_url = format!("http://127.0.0.1:{}", args.backend_port);
    let backend = reqwest::Client::builder()
        .pool_max_idle_per_host(8)
        .timeout(Duration::from_secs(600))
        .build()?;

    let registry = Arc::new(Registry::new());
    let request_counter = IntCounterVec::new(
        Opts::new(
            "inferenced_requests_total",
            "Total inference requests by route and status class.",
        ),
        &["route", "status"],
    )?;
    registry.register(Box::new(request_counter.clone()))?;

    let allow = Arc::new(cidr::parse_list(&args.allow_cidrs)?);

    let state = AppState {
        backend: Arc::new(backend),
        backend_url,
        registry: registry.clone(),
        request_counter,
        allow,
        supervisor: supervisor.clone(),
    };

    let app = Router::new()
        .route("/healthz", get(healthz))
        .route("/metrics", get(metrics_handler))
        .route("/", get(index))
        .merge(admin::router(state.clone()))
        // Catch-all proxies anything else to mlx_lm.server. The OpenAI
        // routes (/v1/chat/completions, /v1/completions, /v1/models) all
        // flow through here transparently with full SSE streaming.
        .fallback(any(proxy))
        .with_state(state)
        .layer(TraceLayer::new_for_http());

    let listener = tokio::net::TcpListener::bind(args.bind)
        .await
        .with_context(|| format!("binding {}", args.bind))?;
    info!(addr = %listener.local_addr()?, "listening");

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal(supervisor))
    .await
    .context("axum serve failed")?;

    Ok(())
}

async fn index() -> impl IntoResponse {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        concat!(
            "<!doctype html><html><body>",
            "<h1>inferenced</h1>",
            "<p>OpenAI-compatible inference daemon backed by MLX. Try:</p>",
            "<ul>",
            "<li><a href=\"/v1/models\">/v1/models</a></li>",
            "<li><a href=\"/healthz\">/healthz</a></li>",
            "<li><a href=\"/metrics\">/metrics</a></li>",
            "</ul></body></html>",
        ),
    )
}

async fn healthz(State(state): State<AppState>) -> impl IntoResponse {
    let url = format!("{}/v1/models", state.backend_url);
    match state.backend.get(&url).send().await {
        Ok(r) if r.status().is_success() => (StatusCode::OK, "ok\n").into_response(),
        Ok(r) => (
            StatusCode::SERVICE_UNAVAILABLE,
            format!("backend status {}\n", r.status()),
        )
            .into_response(),
        Err(e) => (
            StatusCode::SERVICE_UNAVAILABLE,
            format!("backend unreachable: {e}\n"),
        )
            .into_response(),
    }
}

async fn metrics_handler(State(state): State<AppState>) -> impl IntoResponse {
    let mut buf = Vec::with_capacity(2048);
    let encoder = TextEncoder::new();
    if let Err(e) = encoder.encode(&state.registry.gather(), &mut buf) {
        error!(error = %e, "failed to encode metrics");
        return (StatusCode::INTERNAL_SERVER_ERROR, "encode failure").into_response();
    }
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/plain; version=0.0.4")],
        buf,
    )
        .into_response()
}

async fn proxy(
    State(state): State<AppState>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<SocketAddr>,
    req: Request,
) -> Response {
    if !state.allow.iter().any(|c| c.contains(&peer.ip())) {
        warn!(peer = %peer.ip(), "rejecting request from disallowed source");
        state
            .request_counter
            .with_label_values(&["proxy", "denied"])
            .inc();
        return (StatusCode::FORBIDDEN, "source not allowed\n").into_response();
    }

    match forward(&state, req).await {
        Ok(resp) => {
            let label = status_class(resp.status());
            state
                .request_counter
                .with_label_values(&["proxy", label])
                .inc();
            resp
        }
        Err(e) => {
            error!(error = %e, "proxy failure");
            state
                .request_counter
                .with_label_values(&["proxy", "5xx"])
                .inc();
            (StatusCode::BAD_GATEWAY, format!("upstream error: {e}\n")).into_response()
        }
    }
}

async fn forward(state: &AppState, req: Request) -> Result<Response> {
    let (parts, body) = req.into_parts();
    let path_and_query = parts
        .uri
        .path_and_query()
        .map(|p| p.as_str())
        .unwrap_or("/");
    let target_url = format!("{}{}", state.backend_url, path_and_query);

    let collected = axum::body::to_bytes(body, 32 * 1024 * 1024).await?;
    let method = reqwest::Method::from_bytes(parts.method.as_str().as_bytes())?;
    let mut upstream_req = state.backend.request(method, &target_url);

    for (name, value) in parts.headers.iter() {
        if is_hop_by_hop(name) {
            continue;
        }
        if let Ok(v) = reqwest::header::HeaderValue::from_bytes(value.as_bytes()) {
            if let Ok(n) = reqwest::header::HeaderName::from_bytes(name.as_str().as_bytes()) {
                upstream_req = upstream_req.header(n, v);
            }
        }
    }
    let upstream_req = upstream_req.body(collected.to_vec());

    let resp = upstream_req.send().await?;
    let status = StatusCode::from_u16(resp.status().as_u16())?;
    let mut builder = Response::builder().status(status);
    for (name, value) in resp.headers().iter() {
        if is_hop_by_hop_reqwest(name) {
            continue;
        }
        if let (Ok(n), Ok(v)) = (
            HeaderName::from_bytes(name.as_str().as_bytes()),
            HeaderValue::from_bytes(value.as_bytes()),
        ) {
            builder = builder.header(n, v);
        }
    }
    let stream = resp.bytes_stream();
    Ok(builder.body(Body::from_stream(stream))?)
}

fn is_hop_by_hop(name: &header::HeaderName) -> bool {
    matches!(
        name.as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailers"
            | "transfer-encoding"
            | "upgrade"
            | "host"
    )
}

fn is_hop_by_hop_reqwest(name: &reqwest::header::HeaderName) -> bool {
    matches!(
        name.as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailers"
            | "transfer-encoding"
            | "upgrade"
    )
}

fn status_class(s: StatusCode) -> &'static str {
    match s.as_u16() {
        200..=299 => "2xx",
        300..=399 => "3xx",
        400..=499 => "4xx",
        500..=599 => "5xx",
        _ => "other",
    }
}

async fn shutdown_signal(supervisor: Supervisor) {
    let ctrl_c = async {
        signal::ctrl_c().await.ok();
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut s) = signal::unix::signal(signal::unix::SignalKind::terminate()) {
            s.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => info!("ctrl-c, shutting down"),
        _ = terminate => info!("SIGTERM, shutting down"),
    }
    supervisor.shutdown().await;
}

mod cidr {
    //! Minimal CIDR matcher (IPv4 + IPv6) so we don't pull in another
    //! crate just for source-IP allow-listing.

    use anyhow::{Context, Result, anyhow};
    use std::net::IpAddr;

    #[derive(Debug, Clone)]
    pub enum Cidr {
        V4 { addr: u32, mask: u32 },
        V6 { addr: u128, mask: u128 },
    }

    impl Cidr {
        pub fn contains(&self, ip: &IpAddr) -> bool {
            match (self, ip) {
                (Cidr::V4 { addr, mask }, IpAddr::V4(v4)) => {
                    let n = u32::from_be_bytes(v4.octets());
                    (n & mask) == (addr & mask)
                }
                (Cidr::V6 { addr, mask }, IpAddr::V6(v6)) => {
                    let n = u128::from_be_bytes(v6.octets());
                    (n & mask) == (addr & mask)
                }
                _ => false,
            }
        }
    }

    pub fn parse_list(s: &str) -> Result<Vec<Cidr>> {
        s.split(',')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(parse_one)
            .collect()
    }

    fn parse_one(s: &str) -> Result<Cidr> {
        let (addr_str, prefix_str) = s
            .split_once('/')
            .with_context(|| format!("expected CIDR (a.b.c.d/n), got {s:?}"))?;
        let prefix: u8 = prefix_str.parse()?;
        let addr: IpAddr = addr_str.parse()?;
        match addr {
            IpAddr::V4(v4) => {
                if prefix > 32 {
                    return Err(anyhow!("ipv4 prefix > 32"));
                }
                let mask = if prefix == 0 {
                    0
                } else {
                    !0u32 << (32 - prefix)
                };
                Ok(Cidr::V4 {
                    addr: u32::from_be_bytes(v4.octets()),
                    mask,
                })
            }
            IpAddr::V6(v6) => {
                if prefix > 128 {
                    return Err(anyhow!("ipv6 prefix > 128"));
                }
                let mask = if prefix == 0 {
                    0
                } else {
                    !0u128 << (128 - prefix)
                };
                Ok(Cidr::V6 {
                    addr: u128::from_be_bytes(v6.octets()),
                    mask,
                })
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::str::FromStr;

        #[test]
        fn v4_match() {
            let c = parse_one("100.64.0.0/10").unwrap();
            assert!(c.contains(&IpAddr::from_str("100.72.133.26").unwrap()));
            assert!(!c.contains(&IpAddr::from_str("192.168.1.1").unwrap()));
        }

        #[test]
        fn v6_match() {
            let c = parse_one("fd7a:115c:a1e0::/48").unwrap();
            assert!(c.contains(&IpAddr::from_str("fd7a:115c:a1e0::1").unwrap()));
            assert!(!c.contains(&IpAddr::from_str("fe80::1").unwrap()));
        }

        #[test]
        fn loopback() {
            let c = parse_one("127.0.0.0/8").unwrap();
            assert!(c.contains(&IpAddr::from_str("127.0.0.1").unwrap()));
        }

        #[test]
        fn list() {
            let cs = parse_list("127.0.0.0/8, 100.64.0.0/10").unwrap();
            assert_eq!(cs.len(), 2);
        }
    }
}
