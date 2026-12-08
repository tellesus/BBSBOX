// SPDX-License-Identifier: AGPL-3.0-or-later
//! Plain-HTTP welcome page: serves only the public connection card and CA certificate,
//! so a phone can fetch the CA before it trusts the node's HTTPS certificate.
use axum::{
    Router,
    body::Body,
    http::{StatusCode, header},
    response::Response,
    routing::get,
};
use serde::{Deserialize, Serialize};
use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
};

const MAX_CARD: u64 = 256 * 1024;
const MAX_CA: u64 = 64 * 1024;
const MAX_PUBLIC: u64 = 64 * 1024;

/// Optional `welcome` section of the node configuration.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Welcome {
    /// Unprivileged plain-HTTP port, served on the same addresses as HTTPS.
    pub port: u16,
    /// Directory holding the exported public card: `connect.html`, `ca.pem`, `node.json`.
    pub directory: PathBuf,
}

impl Welcome {
    pub fn validate(&self, https_port: u16) -> Result<(), &'static str> {
        if self.port < 1024 || self.port == https_port {
            return Err("welcome port must be unprivileged and differ from the HTTPS port");
        }
        if !self.directory.is_absolute()
            || self
                .directory
                .components()
                .any(|part| matches!(part, std::path::Component::ParentDir))
        {
            return Err("welcome directory must be absolute without parent traversal");
        }
        Ok(())
    }
}

struct Card {
    page: Vec<u8>,
    ca: Vec<u8>,
    public: Vec<u8>,
}

fn read_bounded(path: &Path, limit: u64) -> std::io::Result<Vec<u8>> {
    let file = std::fs::File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other(
            "welcome card member is not a regular file",
        ));
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(std::io::Error::other("welcome card member is too large"));
    }
    Ok(bytes)
}

fn load(welcome: &Welcome) -> std::io::Result<Card> {
    let ca = read_bounded(&welcome.directory.join("ca.pem"), MAX_CA)?;
    if !ca.starts_with(b"-----BEGIN CERTIFICATE-----")
        || ca.windows(11).any(|w| w == b"PRIVATE KEY")
    {
        return Err(std::io::Error::other(
            "welcome ca.pem must be a public certificate",
        ));
    }
    Ok(Card {
        page: read_bounded(&welcome.directory.join("connect.html"), MAX_CARD)?,
        ca,
        public: read_bounded(&welcome.directory.join("node.json"), MAX_PUBLIC)?,
    })
}

fn reply(bytes: &[u8], mime: &'static str, download: Option<&'static str>) -> Response {
    let mut response = Response::builder()
        .header(header::CONTENT_TYPE, mime)
        .header(header::CACHE_CONTROL, "no-cache")
        .header("x-content-type-options", "nosniff")
        .header("referrer-policy", "no-referrer")
        .header(
            "content-security-policy",
            "default-src 'none'; style-src 'unsafe-inline'; img-src data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
        );
    if let Some(name) = download {
        response = response.header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{name}\""),
        );
    }
    response
        .body(Body::from(bytes.to_vec()))
        .expect("fixed welcome headers")
}

/// Build the welcome router. Reads the card once so a broken card fails startup.
pub fn router(welcome: &Welcome) -> std::io::Result<Router> {
    let card = Arc::new(load(welcome)?);
    let page = card.clone();
    let ca = card.clone();
    let crt = card.clone();
    let public = card;
    Ok(Router::new()
        .route(
            "/",
            get(move || async move { reply(&page.page, "text/html; charset=utf-8", None) }),
        )
        .route(
            "/ca.pem",
            get(move || async move {
                reply(&ca.ca, "application/x-x509-ca-cert", Some("bbsbox-ca.pem"))
            }),
        )
        .route(
            "/ca.crt",
            get(move || async move {
                reply(&crt.ca, "application/x-x509-ca-cert", Some("bbsbox-ca.crt"))
            }),
        )
        .route(
            "/node.json",
            get(move || async move { reply(&public.public, "application/json", None) }),
        )
        .fallback(|| async {
            Response::builder()
                .status(StatusCode::NOT_FOUND)
                .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
                .body(Body::from("Not found. Open / for the connection card.\n"))
                .expect("fixed welcome headers")
        }))
}
