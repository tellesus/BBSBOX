// SPDX-License-Identifier: AGPL-3.0-or-later
//! Local node lifecycle, HTTPS policy and browser entry points.
use axum::{
    Json, Router,
    body::Body,
    extract::{Request, State},
    http::{HeaderValue, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use bbsbox_identity::node::NodeSigner;
use bbsbox_storage::{
    Migration,
    writer::{Config as WriterConfig, Priority, Writer},
};
use serde::{Deserialize, Serialize};
use std::{
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
pub mod cli;
pub mod federation;
mod games;
pub mod operator;
mod passports;
pub mod peering;
pub mod release_operator;
mod session;
pub mod welcome;
use tower::ServiceExt;
/// No filesystem, identity or listener is opened when reporting compiled compatibility.
pub fn release_profile() -> bbsbox_maintenance::release_payload::RuntimeProfile {
    release_profile_for_registry(&migrations())
}
/// Trusted first-party assembly uses one compiled registry for reporting and execution.
pub fn release_profile_for_registry(
    registry: &[Migration],
) -> bbsbox_maintenance::release_payload::RuntimeProfile {
    let mut module_migrations = registry
        .iter()
        .map(bbsbox_maintenance::release::ModuleMigration::from)
        .collect::<Vec<_>>();
    module_migrations.sort_by(|a, b| (&a.module, a.version).cmp(&(&b.module, b.version)));
    bbsbox_maintenance::release_payload::RuntimeProfile {
        format: bbsbox_maintenance::release_payload::PROFILE.into(),
        version: env!("CARGO_PKG_VERSION").into(),
        target: if cfg!(all(
            target_os = "linux",
            target_arch = "x86_64",
            target_env = "gnu"
        )) {
            "debian13-amd64".into()
        } else {
            format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
        },
        core_schema: bbsbox_storage::schema_version(),
        // Conservative direct-reader claim. Earlier schemas require migration, not rollback reads.
        readable_core_schemas: vec![bbsbox_storage::schema_version()],
        module_migrations,
    }
}
const MAX_CONFIG: u64 = 65536;
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub format: String,
    pub name: String,
    pub bind: SocketAddr,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_binds: Vec<SocketAddr>,
    pub origin: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_origins: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub game_origin: Option<String>,
    pub database: PathBuf,
    pub certificate: PathBuf,
    pub certificate_key: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub welcome: Option<welcome::Welcome>,
    /// Pinned peers this node dials over HTTPS for live exchange (M15).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub peers: Vec<peering::PeerLink>,
}
impl Config {
    pub fn read(path: &Path) -> Result<Self> {
        use std::io::Read;
        let file = std::fs::File::open(path)?;
        let mut bytes = vec![];
        file.take(MAX_CONFIG + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_CONFIG {
            return Err("node configuration exceeds 64 KiB".into());
        }
        let config: Self = serde_json::from_slice(&bytes)?;
        config.validate()?;
        Ok(config)
    }
    pub fn validate(&self) -> Result<()> {
        if self.format != "bbsbox.node-config/v1"
            || self.name.trim().is_empty()
            || self.name.chars().count() > 64
            || self.name.chars().any(char::is_control)
        {
            return Err("invalid node configuration format/name".into());
        }
        if self.additional_binds.len() > 8 {
            return Err("at most eight additional listeners are supported".into());
        }
        let mut listeners = std::collections::BTreeSet::new();
        for bind in std::iter::once(&self.bind).chain(&self.additional_binds) {
            let local = match bind.ip() {
                IpAddr::V4(ip) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
                IpAddr::V6(ip) => {
                    ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local()
                }
            };
            if !local
                || bind.port() < 1024
                || bind.port() != self.bind.port()
                || !listeners.insert(bind)
            {
                return Err("bind must be an explicit local address and unprivileged port".into());
            }
        }
        if let Some(welcome) = &self.welcome {
            welcome.validate(self.bind.port())?;
        }
        peering::validate(&self.peers)?;
        if self.additional_origins.len() > 8 {
            return Err("at most eight additional local origins are supported".into());
        }
        let mut seen = std::collections::BTreeSet::new();
        for origin in std::iter::once(&self.origin).chain(&self.additional_origins) {
            let authority = self.origin_authority(origin)?;
            if !seen.insert(authority) {
                return Err("duplicate local origin".into());
            }
        }
        if let Some(origin) = &self.game_origin {
            let authority: axum::http::uri::Authority = self.origin_authority(origin)?.parse()?;
            let host = authority.host().trim_matches(['[', ']']);
            let local = match host.parse::<IpAddr>() {
                Ok(IpAddr::V4(ip)) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
                Ok(IpAddr::V6(ip)) => {
                    ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local()
                }
                Err(_) => host == "localhost" || host.ends_with(".home.arpa"),
            };
            if !local
                || seen.iter().any(|core| {
                    core.parse::<axum::http::uri::Authority>()
                        .is_ok_and(|core| {
                            let core_host =
                                core.host().trim_matches(['[', ']']).trim_end_matches('.');
                            core_host.eq_ignore_ascii_case(host)
                                || core_host
                                    .parse::<IpAddr>()
                                    .is_ok_and(|core_ip| host.parse::<IpAddr>() == Ok(core_ip))
                        })
                })
            {
                return Err("game origin must be local HTTPS on a separate host".into());
            }
        }
        for path in [&self.database, &self.certificate, &self.certificate_key] {
            if !path.is_absolute()
                || path
                    .components()
                    .any(|p| matches!(p, std::path::Component::ParentDir))
            {
                return Err("node paths must be absolute without parent traversal".into());
            }
        }
        if self.certificate == self.certificate_key
            || self.database == self.certificate
            || self.database == self.certificate_key
        {
            return Err("node storage and TLS paths must be distinct".into());
        }
        Ok(())
    }
    fn origin_authority(&self, origin: &str) -> Result<String> {
        let uri: Uri = origin.parse()?;
        let authority = uri.authority().ok_or("HTTPS origin has no authority")?;
        let port = authority.port_u16().unwrap_or(443);
        if uri.scheme_str() != Some("https")
            || uri.path_and_query().is_some_and(|p| p.as_str() != "/")
            || authority.as_str().contains('@')
            || authority.host().is_empty()
            || port != self.bind.port()
        {
            return Err("origin must be a bare HTTPS origin matching the listening port".into());
        }
        if origin.ends_with('/') {
            return Err("origin must omit its trailing slash".into());
        }
        Ok(authority.as_str().into())
    }
    fn authorities(&self) -> Result<Vec<String>> {
        self.validate()?;
        std::iter::once(&self.origin)
            .chain(&self.additional_origins)
            .map(|origin| self.origin_authority(origin))
            .collect()
    }
}
pub fn migrations() -> Vec<Migration> {
    let mut migrations = bbsbox_identity::migrations();
    migrations.extend(bbsbox_event_core::migrations());
    migrations.extend(bbsbox_settings::migrations());
    migrations.extend(bbsbox_discussions::migrations());
    migrations.extend(bbsbox_mail::migrations());
    migrations.extend(bbsbox_profiles::migrations());
    migrations.extend(bbsbox_social::migrations());
    migrations.extend(bbsbox_gatherings::migrations());
    migrations.extend(bbsbox_groups::migrations());
    migrations.extend(bbsbox_files::migrations());
    migrations.extend(bbsbox_sync::migrations());
    migrations.extend(bbsbox_pigeon::migrations());
    migrations
}
#[derive(Clone, Serialize)]
pub struct NodeInfo {
    pub format: &'static str,
    pub name: String,
    pub node_id: String,
    pub version: &'static str,
    pub status: &'static str,
}
#[derive(Clone)]
struct AppState {
    info: Arc<NodeInfo>,
    authorities: Arc<[String]>,
    game: Option<(String, Router)>,
}
pub struct Runtime {
    writer: Writer,
    signer: Arc<NodeSigner>,
    info: NodeInfo,
    game: Option<Arc<games::Service>>,
}
impl Runtime {
    pub async fn start(config: &Config) -> Result<Self> {
        Self::start_with_registry(config, migrations()).await
    }
    pub async fn start_with_registry(config: &Config, registry: Vec<Migration>) -> Result<Self> {
        Self::start_expected(config, registry, None, games::Backend::Development).await
    }
    pub async fn start_existing_with_registry(
        config: &Config,
        registry: Vec<Migration>,
        expected: bbsbox_credentials::NodeId,
    ) -> Result<Self> {
        Self::start_expected(
            config,
            registry,
            Some(expected),
            games::Backend::Development,
        )
        .await
    }
    async fn start_expected(
        config: &Config,
        registry: Vec<Migration>,
        expected: Option<bbsbox_credentials::NodeId>,
        game_backend: games::Backend,
    ) -> Result<Self> {
        config.validate()?;
        if let Some(node) = expected
            && NodeSigner::inspect_existing(&config.database)? != node
        {
            return Err("existing runtime identity differs from its expected node".into());
        }
        let writer = Writer::start(&config.database, registry, WriterConfig::default())?;
        let signer = writer
            .handle()
            .submit_service(Priority::Interactive, move |database| {
                let signer = match expected {
                    Some(node) => NodeSigner::start_existing(database, node),
                    None => NodeSigner::start(database),
                }?;
                if let Err(error) = database
                    .collect_blobs(64)
                    .and_then(|_| database.recover_blob_orphans(64))
                {
                    eprintln!("Local blob cleanup will be retried at startup: {error}");
                }
                Ok::<_, bbsbox_identity::Error>(signer)
            })?
            .wait()
            .await?;
        let info = NodeInfo {
            format: "bbsbox.node-info/v1",
            name: config.name.clone(),
            node_id: signer.id().to_string(),
            version: env!("CARGO_PKG_VERSION"),
            status: "ready",
        };
        let signer = Arc::new(signer);
        let game = if let Some(origin) = config.game_origin.clone() {
            let database = config.database.clone();
            let signer = signer.clone();
            Some(Arc::new(
                tokio::task::spawn_blocking(move || {
                    games::Service::start(origin, database, signer, game_backend)
                })
                .await??,
            ))
        } else {
            None
        };
        Ok(Self {
            writer,
            signer,
            info,
            game,
        })
    }
    pub fn info(&self) -> &NodeInfo {
        &self.info
    }
    /// Runs one live exchange with a pinned peer through the running writer. Blocking: call it
    /// from a blocking thread. The background dialers use the same path over HTTPS.
    pub fn exchange_with_peer(
        &self,
        node: [u8; 32],
        transport: &mut dyn bbsbox_sync::protocol::Transport,
    ) -> std::result::Result<bbsbox_sync::protocol::ExchangeReport, String> {
        peering::exchange_once(self.writer.handle(), self.signer.clone(), node, transport)
    }
    pub async fn shutdown(self) -> Result<()> {
        tokio::task::spawn_blocking(move || self.writer.shutdown()).await??;
        Ok(())
    }
}
async fn health(State(state): State<AppState>) -> Json<NodeInfo> {
    Json(state.info.as_ref().clone())
}
async fn policy(State(state): State<AppState>, mut request: Request, next: Next) -> Response {
    const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'";
    let authority = request.uri().authority().map(|a| a.as_str()).or_else(|| {
        request
            .headers()
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
    });
    let conflicting_host = request
        .headers()
        .get_all(header::HOST)
        .iter()
        .any(|value| value.to_str().ok() != authority);
    let known = authority.filter(|value| state.authorities.iter().any(|a| a == value));
    let invalid_scheme = request.uri().scheme_str().is_some_and(|s| s != "https");
    let game_router = state
        .game
        .as_ref()
        .filter(|(game, _)| Some(game.as_str()) == authority);
    let content_policy = if known.is_some()
        && request.method() == axum::http::Method::GET
        && request.uri().path() == "/games/"
        && let Some((authority, _)) = &state.game
    {
        HeaderValue::from_str(&format!("{POLICY} https://{authority}"))
            .expect("validated local origin")
    } else {
        HeaderValue::from_static(POLICY)
    };
    let mut response =
        if let Some((_, router)) = game_router.filter(|_| !conflicting_host && !invalid_scheme) {
            if request.headers().contains_key(header::COOKIE) {
                StatusCode::FORBIDDEN.into_response()
            } else {
                router
                    .clone()
                    .oneshot(request)
                    .await
                    .unwrap_or_else(|error| match error {})
            }
        } else if let Some(authority) = known.filter(|_| !conflicting_host && !invalid_scheme) {
            let origin = session::RequestOrigin(format!("https://{authority}"));
            request.extensions_mut().insert(origin);
            next.run(request).await
        } else {
            (
                StatusCode::MISDIRECTED_REQUEST,
                "Unknown local node address.",
            )
                .into_response()
        };
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::CONTENT_SECURITY_POLICY, content_policy);
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers
        .entry(header::REFERRER_POLICY)
        .or_insert(HeaderValue::from_static("no-referrer"));
    response
}
fn asset(content: &'static str, mime: &'static str) -> Response {
    Response::builder()
        .header(header::CONTENT_TYPE, mime)
        .body(Body::from(content))
        .expect("fixed asset headers")
}
pub fn app(config: &Config, runtime: &Runtime) -> Result<Router> {
    let state = AppState {
        info: Arc::new(runtime.info().clone()),
        authorities: config.authorities()?.into(),
        game: match (&config.game_origin, &runtime.game) {
            (Some(origin), Some(game)) => Some((
                config.origin_authority(origin)?,
                games::router(game.clone()),
            )),
            (None, None) => None,
            _ => return Err("game origin differs from the started runtime".into()),
        },
    };
    Ok(Router::new()
        .route("/api/v1/node", get(health))
        .with_state(state.clone())
        .merge(peering::router(
            runtime.writer.handle(),
            runtime.signer.clone(),
        ))
        .merge(session::router(
            config,
            runtime.writer.handle(),
            runtime.signer.clone(),
            runtime.game.clone(),
        )?)
        .layer(middleware::from_fn_with_state(state, policy)))
}
async fn stop_signal() -> Result<()> {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        tokio::select! {result=tokio::signal::ctrl_c()=>{result?;},_=term.recv()=>{}}
    }
    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c().await?;
    }
    Ok(())
}
pub async fn serve(config: Config) -> Result<()> {
    serve_with_registry(config, migrations()).await
}
pub async fn serve_with_registry(config: Config, registry: Vec<Migration>) -> Result<()> {
    let expected = NodeSigner::inspect_existing(&config.database)?;
    serve_existing_with_registry(config, registry, expected).await
}
pub async fn serve_existing_with_registry(
    config: Config,
    registry: Vec<Migration>,
    expected: bbsbox_credentials::NodeId,
) -> Result<()> {
    serve_existing_with_game_backend(config, registry, expected, games::Backend::Development).await
}

async fn serve_existing_with_game_backend(
    config: Config,
    registry: Vec<Migration>,
    expected: bbsbox_credentials::NodeId,
    game_backend: games::Backend,
) -> Result<()> {
    config.validate()?;
    rustls::crypto::ring::default_provider()
        .install_default()
        .map_err(|_| "TLS provider initialization failed")?;
    // Reject unusable TLS material before creating node storage or opening a listener.
    let tls = axum_server::tls_rustls::RustlsConfig::from_pem_file(
        &config.certificate,
        &config.certificate_key,
    )
    .await?;
    // Peer CAs are read up front too, so a bad peer entry fails before serving.
    let peer_links = peering::prepare(&config.peers)?;
    // Bind every configured address before activating any HTTP service. A partial
    // listener set must never advertise readiness after another bind fails.
    let mut prepared = Vec::new();
    let mut handles = Vec::new();
    for address in std::iter::once(&config.bind).chain(&config.additional_binds) {
        let listener = tokio::net::TcpListener::bind(address).await?.into_std()?;
        let handle = axum_server::Handle::new();
        prepared.push(axum_server::from_tcp_rustls(listener, tls.clone())?.handle(handle.clone()));
        handles.push(handle);
    }
    // The plain-HTTP welcome listeners serve only the public card; bind them up front too.
    let mut welcome_listeners = Vec::new();
    let welcome_router = match &config.welcome {
        Some(welcome) => {
            let router = welcome::router(welcome)?;
            for address in std::iter::once(&config.bind).chain(&config.additional_binds) {
                let address = SocketAddr::new(address.ip(), welcome.port);
                let listener = tokio::net::TcpListener::bind(address).await?.into_std()?;
                let handle = axum_server::Handle::new();
                welcome_listeners.push(axum_server::from_tcp(listener)?.handle(handle.clone()));
                handles.push(handle);
            }
            Some(router)
        }
        None => None,
    };
    let runtime = Runtime::start_expected(&config, registry, Some(expected), game_backend).await?;
    let router = app(&config, &runtime)?;
    let mut servers = tokio::task::JoinSet::new();
    for server in prepared {
        let service = router.clone().into_make_service();
        servers.spawn(async move { server.serve(service).await });
    }
    if let Some(welcome_router) = welcome_router {
        for server in welcome_listeners {
            let service = welcome_router.clone().into_make_service();
            servers.spawn(async move { server.serve(service).await });
        }
    }
    println!("BBSBOX {} at {}", runtime.info().node_id, config.origin);
    let dialers = peering::start(peer_links, runtime.writer.handle(), runtime.signer.clone());
    let mut outcome: Result<()> = tokio::select! {
        result = stop_signal() => result,
        result = servers.join_next() => match result.expect("at least one server") {
            Ok(result) => result.map_err(Into::into),
            Err(error) => Err(error.into()),
        },
    };
    dialers.stop().await;
    for handle in handles {
        handle.graceful_shutdown(Some(Duration::from_secs(10)));
    }
    while let Some(result) = servers.join_next().await {
        let completion: Result<()> = match result {
            Ok(result) => result.map_err(Into::into),
            Err(error) => Err(error.into()),
        };
        if outcome.is_ok() {
            outcome = completion;
        }
    }
    runtime.shutdown().await?;
    outcome
}
