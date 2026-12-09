// SPDX-License-Identifier: AGPL-3.0-or-later
//! Game Passport envelopes (C04, M18 slice A).
//!
//! A game worker issues a snapshot; the core wraps it in an envelope that binds the game, schemas,
//! character, export and predecessor IDs, the owning local player, the issuing node and the
//! snapshot hash, and signs it with the node key. The envelope is evidence that the node issued
//! the snapshot. It does not prove that the person importing it owns the character: destination
//! acceptance stays an operator (GM) decision until owner-signed import intents land in slice B.
use super::{Manifest, sessions::PlayerId};
use bbsbox_credentials::NodeId;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const FORMAT: &str = "bbsbox.game-passport/v1";
/// Copy/import branches: the origin keeps its own playable character.
pub const SEMANTICS: &str = "copy";
const DOMAIN: &[u8] = b"BBSBOX game passport v1\0";
/// Largest envelope accepted from a file or a request.
pub const MAX_ENVELOPE: usize = 16 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Passport {
    pub format: String,
    pub game_id: String,
    pub worker_version: String,
    pub state_schema: u32,
    pub passport_schema: u32,
    pub character: String,
    pub export: String,
    pub predecessor: Option<String>,
    pub owner: String,
    pub issuer: String,
    pub issuer_key: String,
    pub semantics: String,
    pub issued_at: i64,
    pub snapshot_sha256: String,
    /// The game's own snapshot as exact JSON text, so the hash covers the bytes the game wrote.
    pub snapshot: String,
    pub signature: String,
}

/// Everything the signature covers, in a fixed field order.
#[derive(Serialize)]
struct Signed<'a> {
    format: &'a str,
    game_id: &'a str,
    worker_version: &'a str,
    state_schema: u32,
    passport_schema: u32,
    character: &'a str,
    export: &'a str,
    predecessor: Option<&'a str>,
    owner: &'a str,
    issuer: &'a str,
    issuer_key: &'a str,
    semantics: &'a str,
    issued_at: i64,
    snapshot_sha256: &'a str,
}

impl Passport {
    fn message(&self) -> Vec<u8> {
        let signed = Signed {
            format: &self.format,
            game_id: &self.game_id,
            worker_version: &self.worker_version,
            state_schema: self.state_schema,
            passport_schema: self.passport_schema,
            character: &self.character,
            export: &self.export,
            predecessor: self.predecessor.as_deref(),
            owner: &self.owner,
            issuer: &self.issuer,
            issuer_key: &self.issuer_key,
            semantics: &self.semantics,
            issued_at: self.issued_at,
            snapshot_sha256: &self.snapshot_sha256,
        };
        let mut message = DOMAIN.to_vec();
        message.extend(serde_json::to_vec(&signed).expect("plain fields serialize"));
        message
    }

    /// The export ID as bytes, for idempotent import.
    pub fn export_id(&self) -> Result<[u8; 16], Error> {
        let mut id = [0; 16];
        hex::decode_to_slice(&self.export, &mut id).map_err(|_| Error::Malformed)?;
        Ok(id)
    }

    pub fn issuer(&self) -> Result<NodeId, Error> {
        self.issuer.parse().map_err(|_| Error::Malformed)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Malformed,
    WrongGame,
    BadSignature,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Malformed => "The file is not a BBSBOX Game Passport.",
            Self::WrongGame => "The passport is for a game or schema this node does not run.",
            Self::BadSignature => "The passport signature or snapshot hash does not match.",
        })
    }
}

impl std::error::Error for Error {}

/// What the worker returned for an export.
pub struct Issued {
    pub passport_schema: u32,
    pub character: String,
    pub predecessor: Option<String>,
    pub snapshot: String,
}

/// Wrap and sign a worker-issued snapshot for this node.
#[allow(clippy::too_many_arguments)]
pub fn issue(
    manifest: &Manifest,
    node: NodeId,
    node_key: [u8; 32],
    owner: PlayerId,
    export: [u8; 16],
    issued_at: i64,
    issued: Issued,
    sign: impl FnOnce(&[u8]) -> Result<[u8; 64], Error>,
) -> Result<Passport, Error> {
    if !manifest
        .passport_schemas()
        .contains(&issued.passport_schema)
    {
        return Err(Error::WrongGame);
    }
    let mut passport = Passport {
        format: FORMAT.into(),
        game_id: manifest.game_id().into(),
        worker_version: manifest.worker_version().into(),
        state_schema: manifest.state_schema(),
        passport_schema: issued.passport_schema,
        character: issued.character,
        export: hex::encode(export),
        predecessor: issued.predecessor,
        owner: hex::encode(owner.bytes()),
        issuer: node.to_string(),
        issuer_key: hex::encode(node_key),
        semantics: SEMANTICS.into(),
        issued_at,
        snapshot_sha256: hex::encode(Sha256::digest(issued.snapshot.as_bytes())),
        snapshot: issued.snapshot,
        signature: String::new(),
    };
    passport.signature = hex::encode(sign(&passport.message())?);
    verify_envelope(&passport)?;
    Ok(passport)
}

fn hex_bytes<const N: usize>(text: &str) -> Result<[u8; N], Error> {
    if text.len() != 2 * N || !text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(Error::Malformed);
    }
    let mut bytes = [0; N];
    hex::decode_to_slice(text, &mut bytes).map_err(|_| Error::Malformed)?;
    Ok(bytes)
}

fn verify_envelope(p: &Passport) -> Result<(), Error> {
    if p.format != FORMAT || p.semantics != SEMANTICS || p.issued_at < 0 {
        return Err(Error::Malformed);
    }
    hex_bytes::<16>(&p.character)?;
    hex_bytes::<16>(&p.export)?;
    hex_bytes::<16>(&p.owner)?;
    if let Some(predecessor) = &p.predecessor {
        hex_bytes::<16>(predecessor)?;
    }
    let key = hex_bytes::<32>(&p.issuer_key)?;
    if NodeId::from_public_key(&key).map_err(|_| Error::Malformed)? != p.issuer()? {
        return Err(Error::BadSignature);
    }
    if hex_bytes::<32>(&p.snapshot_sha256)?
        != <[u8; 32]>::from(Sha256::digest(p.snapshot.as_bytes()))
    {
        return Err(Error::BadSignature);
    }
    let signature = Signature::from_bytes(&hex_bytes::<64>(&p.signature)?);
    VerifyingKey::from_bytes(&key)
        .map_err(|_| Error::Malformed)?
        .verify_strict(&p.message(), &signature)
        .map_err(|_| Error::BadSignature)
}

/// Parse and verify an envelope for a game this node runs. Says nothing about whether the
/// destination should accept it: that is the game's adapter check plus the operator's decision.
pub fn verify(bytes: &[u8], manifest: &Manifest) -> Result<Passport, Error> {
    if bytes.len() > MAX_ENVELOPE {
        return Err(Error::Malformed);
    }
    let passport: Passport = serde_json::from_slice(bytes).map_err(|_| Error::Malformed)?;
    verify_envelope(&passport)?;
    if passport.game_id != manifest.game_id()
        || !manifest
            .passport_schemas()
            .contains(&passport.passport_schema)
    {
        return Err(Error::WrongGame);
    }
    Ok(passport)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    fn manifest() -> Manifest {
        Manifest::parse(
            br#"{"game_id":"dungeon-demo","worker_version":"0.2.0","state_schema":2,
            "passport_schemas":[1],"launch_entry":"index.html","mode":"persistent-world",
            "profile_components":["character-summary"]}"#,
        )
        .unwrap()
    }

    fn issued() -> Passport {
        let key = SigningKey::from_bytes(&[7; 32]);
        let public = key.verifying_key().to_bytes();
        let owner: PlayerId =
            serde_json::from_value(serde_json::to_value([3u8; 16]).unwrap()).unwrap();
        issue(
            &manifest(),
            NodeId::from_public_key(&public).unwrap(),
            public,
            owner,
            [5; 16],
            1_700_000_000_000,
            Issued {
                passport_schema: 1,
                character: "ab".repeat(16),
                predecessor: None,
                snapshot: r#"{"name":"Mara"}"#.into(),
            },
            |message| Ok(key.sign(message).to_bytes()),
        )
        .unwrap()
    }

    #[test]
    fn issued_passports_verify_and_any_change_breaks_them() {
        let passport = issued();
        let bytes = serde_json::to_vec(&passport).unwrap();
        assert_eq!(verify(&bytes, &manifest()).unwrap(), passport);
        assert_eq!(passport.export_id().unwrap(), [5; 16]);
        for change in [
            |p: &mut Passport| p.snapshot = r#"{"name":"Mallory"}"#.into(),
            |p: &mut Passport| p.owner = "cd".repeat(16),
            |p: &mut Passport| p.issued_at += 1,
            |p: &mut Passport| p.predecessor = Some("00".repeat(16)),
        ] {
            let mut forged = passport.clone();
            change(&mut forged);
            assert!(verify(&serde_json::to_vec(&forged).unwrap(), &manifest()).is_err());
        }
        let mut other_key = passport.clone();
        let stranger = SigningKey::from_bytes(&[9; 32]).verifying_key().to_bytes();
        other_key.issuer_key = hex::encode(stranger);
        assert_eq!(
            verify(&serde_json::to_vec(&other_key).unwrap(), &manifest()),
            Err(Error::BadSignature)
        );
        let mut wrong_schema = passport;
        wrong_schema.passport_schema = 2;
        assert!(verify(&serde_json::to_vec(&wrong_schema).unwrap(), &manifest()).is_err());
        assert_eq!(verify(b"{}", &manifest()), Err(Error::Malformed));
    }
}
