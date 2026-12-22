// SPDX-License-Identifier: AGPL-3.0-or-later
//! Live M15 peer links on a running node.
//!
//! The node answers signed exchange requests at `POST /api/v1/sync` and dials each configured
//! peer over HTTPS on a schedule. HTTPS only carries the bytes: every request and response is
//! signed by a pinned node key (see `bbsbox_sync::protocol`), and the exchange takes short write
//! turns, so web users keep being served while a node dials or answers.
use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, HeaderValue, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::post,
};
use bbsbox_discussions::shared::{self, SharedBoards};
use bbsbox_identity::node::NodeSigner;
use bbsbox_storage::writer::{Handle, Priority};
use bbsbox_sync::{
    Feed,
    protocol::{self, ExchangeReport, Server, Store, Transport, Turn},
};
use http_body_util::{BodyExt, Full, Limited};
use serde::{Deserialize, Serialize};
use std::{
    net::IpAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const PATH: &str = "/api/v1/sync";
const CBOR: &str = "application/cbor";
const MAX_LINKS: usize = 32;
const DEFAULT_INTERVAL: u64 = 300;
const MIN_INTERVAL: u64 = 5;
const MAX_INTERVAL: u64 = 86_400;
const FIRST_DIAL: Duration = Duration::from_secs(3);
const RETRY: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const CALL_TIMEOUT: Duration = Duration::from_secs(20);
const EXCHANGE_DEADLINE: Duration = Duration::from_secs(300);

/// One peer this node dials. The peer must also be pinned with `sync-peer-add` (after comparing
/// fingerprints) and share at least one subscription; this entry only says where to reach it.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PeerLink {
    /// The peer's node id as `sync-identity` prints it (64 hex digits).
    pub node: String,
    /// The peer's bare local HTTPS origin, one of its configured origins.
    pub url: String,
    /// PEM certificate authority the peer's TLS certificate chains to.
    pub ca: PathBuf,
    /// Seconds between exchanges; default 300.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_seconds: Option<u64>,
}

pub(crate) fn local_host(host: &str) -> bool {
    let host = host.trim_matches(['[', ']']).trim_end_matches('.');
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
        Ok(IpAddr::V6(ip)) => {
            ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local()
        }
        Err(_) => {
            let lower = host.to_ascii_lowercase();
            lower == "localhost" || lower.ends_with(".home.arpa")
        }
    }
}

impl PeerLink {
    fn origin(&self) -> crate::Result<(String, String, u16)> {
        let uri: Uri = self.url.parse()?;
        let authority = uri.authority().ok_or("peer url has no address")?;
        if uri.scheme_str() != Some("https")
            || uri.path_and_query().is_some_and(|p| p.as_str() != "/")
            || self.url.ends_with('/')
            || authority.as_str().contains('@')
            || !local_host(authority.host())
        {
            return Err(
                "peer url must be a bare local HTTPS origin (loopback, private LAN or .home.arpa)"
                    .into(),
            );
        }
        let port = authority.port_u16().unwrap_or(443);
        Ok((
            authority.as_str().to_owned(),
            authority.host().trim_matches(['[', ']']).to_owned(),
            port,
        ))
    }
    pub(crate) fn node_bytes(&self) -> crate::Result<[u8; 32]> {
        bbsbox_sync::parse_hex32(&self.node)
            .ok_or_else(|| "peer node must be 64 lowercase hex digits from sync-identity".into())
    }
    fn interval(&self) -> Duration {
        Duration::from_secs(self.interval_seconds.unwrap_or(DEFAULT_INTERVAL))
    }
}

pub(crate) fn validate(links: &[PeerLink]) -> crate::Result<()> {
    if links.len() > MAX_LINKS {
        return Err("at most 32 peer links are supported".into());
    }
    let mut nodes = std::collections::BTreeSet::new();
    for link in links {
        if !nodes.insert(link.node_bytes()?) {
            return Err("duplicate peer link".into());
        }
        link.origin()?;
        if !link.ca.is_absolute()
            || link
                .ca
                .components()
                .any(|p| matches!(p, std::path::Component::ParentDir))
        {
            return Err("peer CA paths must be absolute without parent traversal".into());
        }
        if link
            .interval_seconds
            .is_some_and(|s| !(MIN_INTERVAL..=MAX_INTERVAL).contains(&s))
        {
            return Err("peer interval_seconds must be between 5 and 86400".into());
        }
    }
    Ok(())
}

/// Builds the node's compiled feeds (today: selected shared boards) for one piece of work.
pub(crate) fn with_feeds<T>(signer: &NodeSigner, work: impl FnOnce(&[Feed<'_>]) -> T) -> T {
    let boards = SharedBoards::new(signer);
    let feeds = [Feed {
        module: &boards,
        version: shared::VERSION,
        resource_prefix: shared::PREFIX,
        audience: shared::AUDIENCE,
    }];
    work(&feeds)
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

// ---- Answering ----

#[derive(Clone)]
struct Answering {
    writer: Handle,
    signer: Arc<NodeSigner>,
    server: Arc<Server>,
}

pub(crate) fn router(writer: Handle, signer: Arc<NodeSigner>) -> Router {
    let server = Arc::new(Server::new(&signer));
    Router::new()
        .route(
            PATH,
            post(answer).layer(DefaultBodyLimit::max(protocol::MAX_MESSAGE)),
        )
        .with_state(Answering {
            writer,
            signer,
            server,
        })
}

async fn answer(State(state): State<Answering>, headers: HeaderMap, body: Bytes) -> Response {
    if headers.get(header::CONTENT_TYPE) != Some(&HeaderValue::from_static(CBOR)) {
        return (
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Peer exchange uses application/cbor.",
        )
            .into_response();
    }
    let Answering {
        writer,
        signer,
        server,
    } = state;
    let pending = writer.submit_service(Priority::Background, move |database| {
        with_feeds(&signer, |feeds| {
            server.handle(database, &signer, feeds, &body, now())
        })
    });
    let outcome = match pending {
        Ok(pending) => pending.wait().await,
        Err(_) => return (StatusCode::SERVICE_UNAVAILABLE, "Node is busy.").into_response(),
    };
    match outcome {
        Ok(bytes) => ([(header::CONTENT_TYPE, CBOR)], bytes).into_response(),
        Err(
            bbsbox_sync::Error::UnknownPeer
            | bbsbox_sync::Error::PeerDisabled
            | bbsbox_sync::Error::BadSignature,
        ) => (
            StatusCode::FORBIDDEN,
            "This node has not pinned the caller, or it is disabled.",
        )
            .into_response(),
        Err(bbsbox_sync::Error::Storage(_) | bbsbox_sync::Error::Sqlite(_)) => {
            (StatusCode::SERVICE_UNAVAILABLE, "Node storage is busy.").into_response()
        }
        Err(_) => (StatusCode::BAD_REQUEST, "Malformed exchange request.").into_response(),
    }
}

// ---- Dialing ----

type Sender = hyper::client::conn::http1::SendRequest<Full<Bytes>>;

/// Moves signed exchange messages to one peer over HTTPS, reusing one connection.
pub struct Https {
    runtime: tokio::runtime::Handle,
    connector: tokio_rustls::TlsConnector,
    server_name: rustls::pki_types::ServerName<'static>,
    host: String,
    port: u16,
    authority: String,
    sender: Option<Sender>,
    deadline: Instant,
}

impl Https {
    /// Reads the peer's CA now, so a missing or unusable file fails before any dialing.
    pub fn new(link: &PeerLink, runtime: tokio::runtime::Handle) -> crate::Result<Self> {
        let (authority, host, port) = link.origin()?;
        let connector = connector(&link.ca)?;
        let server_name = rustls::pki_types::ServerName::try_from(host.clone())
            .map_err(|_| "peer url host is not a valid TLS name")?;
        Ok(Self {
            runtime,
            connector,
            server_name,
            host,
            port,
            authority,
            sender: None,
            deadline: Instant::now() + EXCHANGE_DEADLINE,
        })
    }
    fn restart_deadline(&mut self) {
        self.deadline = Instant::now() + EXCHANGE_DEADLINE;
    }
    async fn connect(&self) -> std::result::Result<Sender, String> {
        let tcp = tokio::time::timeout(
            CONNECT_TIMEOUT,
            tokio::net::TcpStream::connect((self.host.as_str(), self.port)),
        )
        .await
        .map_err(|_| format!("could not reach {} in time", self.authority))?
        .map_err(|e| format!("could not reach {}: {e}", self.authority))?;
        tcp.set_nodelay(true).ok();
        let tls = self
            .connector
            .connect(self.server_name.clone(), tcp)
            .await
            .map_err(|e| format!("TLS with {} failed: {e}", self.authority))?;
        let (sender, connection) =
            hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(tls))
                .await
                .map_err(|e| format!("HTTP with {} failed: {e}", self.authority))?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        Ok(sender)
    }
    async fn send(&mut self, request: Vec<u8>) -> std::result::Result<Vec<u8>, String> {
        let mut sender = match self.sender.take() {
            Some(sender) if !sender.is_closed() => sender,
            _ => self.connect().await?,
        };
        sender
            .ready()
            .await
            .map_err(|e| format!("connection to {} closed: {e}", self.authority))?;
        let length = request.len();
        let request = hyper::Request::post(PATH)
            .header(header::HOST, &self.authority)
            .header(header::CONTENT_TYPE, CBOR)
            .header(header::CONTENT_LENGTH, length)
            .body(Full::new(Bytes::from(request)))
            .map_err(|e| e.to_string())?;
        let response = sender
            .send_request(request)
            .await
            .map_err(|e| format!("{} did not answer: {e}", self.authority))?;
        let status = response.status();
        let body = Limited::new(response.into_body(), protocol::MAX_MESSAGE)
            .collect()
            .await
            .map_err(|e| format!("answer from {} was unreadable: {e}", self.authority))?
            .to_bytes();
        self.sender = Some(sender);
        if status != StatusCode::OK {
            let text = String::from_utf8_lossy(&body[..body.len().min(200)]).into_owned();
            return Err(format!("{} answered {status}: {text}", self.authority));
        }
        Ok(body.to_vec())
    }
}

impl Transport for Https {
    fn call(&mut self, request: Vec<u8>) -> std::result::Result<Vec<u8>, String> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err("exchange took too long; it resumes next time".into());
        }
        let runtime = self.runtime.clone();
        runtime
            .block_on(tokio::time::timeout(
                CALL_TIMEOUT.min(left),
                self.send(request),
            ))
            .unwrap_or_else(|_| {
                self.sender = None;
                Err(format!("{} did not answer in time", self.authority))
            })
    }
}

fn connector(ca: &Path) -> crate::Result<tokio_rustls::TlsConnector> {
    use rustls::pki_types::{CertificateDer, pem::PemObject};
    let mut roots = rustls::RootCertStore::empty();
    let mut count = 0;
    for certificate in CertificateDer::pem_file_iter(ca)
        .map_err(|e| format!("cannot read peer CA {}: {e}", ca.display()))?
    {
        let certificate =
            certificate.map_err(|e| format!("cannot read peer CA {}: {e}", ca.display()))?;
        roots
            .add(certificate)
            .map_err(|e| format!("peer CA {} is unusable: {e}", ca.display()))?;
        count += 1;
    }
    if count == 0 {
        return Err(format!("peer CA {} holds no certificate", ca.display()).into());
    }
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_root_certificates(roots)
    .with_no_client_auth();
    Ok(tokio_rustls::TlsConnector::from(Arc::new(config)))
}

/// Database turns through the running node's single writer, behind people's requests.
struct WriterStore {
    writer: Handle,
    signer: Arc<NodeSigner>,
}
impl Store for WriterStore {
    fn turn<T: Send + 'static>(&mut self, work: Turn<T>) -> bbsbox_sync::Result<T> {
        let signer = self.signer.clone();
        self.writer
            .submit_service(Priority::Background, move |database| {
                with_feeds(&signer, |feeds| work(database, feeds))
            })?
            .blocking_wait()
    }
}

/// Runs one exchange with a pinned peer over any transport. Blocking: call from a blocking
/// thread. A failure is recorded as the peer's last contact.
pub(crate) fn exchange_once(
    writer: Handle,
    signer: Arc<NodeSigner>,
    node: [u8; 32],
    transport: &mut dyn Transport,
) -> std::result::Result<ExchangeReport, String> {
    let mut store = WriterStore {
        writer,
        signer: signer.clone(),
    };
    let result = with_feeds(&signer, |feeds| {
        protocol::exchange_with(&mut store, &signer, feeds, &node, transport, now())
    });
    match result {
        Ok(report) => Ok(report),
        Err(bbsbox_sync::Error::UnknownPeer) => Err(format!(
            "{} is not pinned here; run sync-peer-add first",
            bbsbox_sync::hex(&node)
        )),
        Err(error) => {
            let reason = error.to_string();
            let outcome: String = format!("failed: {reason}").chars().take(200).collect();
            let _ = store.turn(Box::new(move |database, _| {
                database.write(bbsbox_storage::disk::Class::Control, 64 * 1024, |tx| {
                    bbsbox_sync::record_contact(tx, &node, "online", now(), &outcome)
                })
            }));
            Err(reason)
        }
    }
}

/// Peer links checked before the node opens storage or listeners.
pub(crate) struct Prepared(Vec<(PeerLink, Https)>);

pub(crate) fn prepare(links: &[PeerLink]) -> crate::Result<Prepared> {
    validate(links)?;
    let runtime = tokio::runtime::Handle::current();
    links
        .iter()
        .map(|link| Ok((link.clone(), Https::new(link, runtime.clone())?)))
        .collect::<crate::Result<_>>()
        .map(Prepared)
}

/// Background dialers; stop them before the writer shuts down.
pub(crate) struct Dialers {
    stop: tokio::sync::watch::Sender<bool>,
    tasks: tokio::task::JoinSet<()>,
}

pub(crate) fn start(prepared: Prepared, writer: Handle, signer: Arc<NodeSigner>) -> Dialers {
    let (stop, _) = tokio::sync::watch::channel(false);
    let mut tasks = tokio::task::JoinSet::new();
    for (link, transport) in prepared.0 {
        let mut stopped = stop.subscribe();
        let (writer, signer) = (writer.clone(), signer.clone());
        tasks.spawn(async move {
            let mut transport = Some(transport);
            let mut delay = FIRST_DIAL;
            // Log the first success, anything that moved, and each change of failure reason.
            let mut last: Option<std::result::Result<(), String>> = None;
            loop {
                tokio::select! {
                    _ = stopped.changed() => return,
                    _ = tokio::time::sleep(delay) => {}
                }
                let (w, s, l) = (writer.clone(), signer.clone(), link.clone());
                let mut t = transport
                    .take()
                    .expect("transport returned after each exchange");
                let joined = tokio::task::spawn_blocking(move || {
                    t.restart_deadline();
                    let outcome = match l.node_bytes() {
                        Ok(node) => exchange_once(w, s, node, &mut t),
                        Err(e) => Err(e.to_string()),
                    };
                    (outcome, t)
                })
                .await;
                let Ok((outcome, t)) = joined else { return };
                transport = Some(t);
                match outcome {
                    Ok(report) => {
                        let moved = report.pulled.accepted
                            + report.pushed.accepted
                            + report.pulled.staged
                            + report.pushed.staged;
                        if moved > 0 || last != Some(Ok(())) {
                            println!("{}", describe(&link, &report));
                        }
                        last = Some(Ok(()));
                        delay = link.interval();
                    }
                    Err(reason) => {
                        if last.as_ref() != Some(&Err(reason.clone())) {
                            eprintln!("Peer {}: exchange failed: {reason}", link.url);
                        }
                        last = Some(Err(reason));
                        delay = link.interval().min(RETRY);
                    }
                }
            }
        });
    }
    Dialers { stop, tasks }
}

pub fn describe(link: &PeerLink, report: &ExchangeReport) -> String {
    let mut text = format!(
        "Peer {}: exchanged {} shared board(s); received {} new, sent {} new",
        link.url,
        report.negotiated.scopes.len(),
        report.pulled.accepted,
        report.pushed.accepted
    );
    if report.pulled.staged + report.pushed.staged > 0 {
        text.push_str(&format!(
            ", {} waiting on earlier posts",
            report.pulled.staged + report.pushed.staged
        ));
    }
    if !report.negotiated.declined.is_empty() {
        text.push_str(&format!(
            "; skipped {} (version differs)",
            report.negotiated.declined.join(", ")
        ));
    }
    text
}

impl Dialers {
    pub(crate) async fn stop(mut self) {
        let _ = self.stop.send(true);
        let drain = async { while self.tasks.join_next().await.is_some() {} };
        if tokio::time::timeout(CALL_TIMEOUT + CONNECT_TIMEOUT, drain)
            .await
            .is_err()
        {
            self.tasks.abort_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(url: &str) -> PeerLink {
        PeerLink {
            node: "ab".repeat(32),
            url: url.into(),
            ca: std::env::temp_dir().join("peer-ca.pem"),
            interval_seconds: None,
        }
    }

    #[test]
    fn peer_links_stay_on_the_local_network() {
        for url in [
            "https://localhost:8443",
            "https://192.168.1.20:8443",
            "https://10.0.0.5",
            "https://[fd00::5]:8443",
            "https://library.home.arpa:8443",
        ] {
            validate(&[link(url)]).unwrap();
        }
        for url in [
            "http://192.168.1.20:8443",
            "https://example.com",
            "https://8.8.8.8",
            "https://192.168.1.20:8443/",
            "https://192.168.1.20:8443/api",
            "https://user@192.168.1.20:8443",
        ] {
            assert!(validate(&[link(url)]).is_err(), "{url}");
        }
        let mut bad = link("https://localhost:8443");
        bad.interval_seconds = Some(1);
        assert!(validate(&[bad]).is_err());
        let mut bad = link("https://localhost:8443");
        bad.node = "xyz".into();
        assert!(validate(&[bad]).is_err());
        let mut bad = link("https://localhost:8443");
        bad.ca = "relative/ca.pem".into();
        assert!(validate(&[bad]).is_err());
        assert!(
            validate(&[
                link("https://localhost:8443"),
                link("https://localhost:8444")
            ])
            .is_err()
        );
    }
}
