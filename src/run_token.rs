//! Per-node Ed25519 signing keys, RFC 8037 JWKS, and short-lived Run JWTs for the remote LLM Gateway.
use crate::{ids, problem::Failure};
use ring::{
    rand::SystemRandom,
    signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey},
};
use serde::{Deserialize, Serialize};
use std::{error::Error, fs, io::Write, path::Path};

pub const GATEWAY_AUDIENCE: &str = "llm-gateway";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct Jwk {
    pub kty: String,
    pub crv: String,
    pub alg: String,
    #[serde(rename = "use")]
    pub key_use: String,
    pub kid: String,
    pub x: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct Jwks {
    pub keys: Vec<Jwk>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct JwtHeader {
    alg: String,
    typ: String,
    kid: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RunClaims {
    pub iss: String,
    pub aud: String,
    pub sub: String,
    pub jti: String,
    pub iat: i64,
    pub exp: i64,
    pub node_id: String,
    pub tenant_id: String,
    pub workspace_id: String,
    pub workspace_epoch: i64,
    pub instance_id: String,
    pub run_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blueprint_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,
}

pub struct NodeSigner {
    node_id: String,
    key: Ed25519KeyPair,
}

impl NodeSigner {
    pub fn load_or_generate(node_id: String, key_path: &Path) -> Result<Self, Box<dyn Error>> {
        if !ids::valid_id(&node_id) {
            return Err("invalid AGENTCLUSTER_NODE_ID".into());
        }
        let key = if key_path.try_exists()? {
            let raw = fs::read(key_path)?;
            let pkcs8 = if raw.iter().all(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'\n' | b'\r' | b' ')
            }) {
                let text = std::str::from_utf8(&raw)?.trim();
                ids::base64url_decode(text).ok_or("invalid base64url node signing key")?
            } else {
                raw
            };
            Ed25519KeyPair::from_pkcs8(&pkcs8)
                .map_err(|_| "invalid Ed25519 PKCS#8 node signing key")?
        } else {
            if let Some(parent) = key_path.parent().filter(|p| !p.as_os_str().is_empty()) {
                fs::create_dir_all(parent)?;
            }
            let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
                .map_err(|_| "failed to generate Ed25519 node signing key")?;
            let tmp_path = key_path.with_extension("key.tmp");
            let mut opts = fs::OpenOptions::new();
            opts.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut file = opts.open(&tmp_path)?;
            file.write_all(pkcs8.as_ref())?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp_path, key_path)?;
            Ed25519KeyPair::from_pkcs8(pkcs8.as_ref())
                .map_err(|_| "failed to parse generated Ed25519 key")?
        };
        Ok(Self { node_id, key })
    }

    pub fn node_id(&self) -> &str {
        &self.node_id
    }

    pub fn jwk(&self) -> Jwk {
        Jwk {
            kty: "OKP".into(),
            crv: "Ed25519".into(),
            alg: "EdDSA".into(),
            key_use: "sig".into(),
            kid: self.node_id.clone(),
            x: ids::base64url_encode(self.key.public_key().as_ref()),
        }
    }

    pub fn jwks(&self) -> Jwks {
        Jwks {
            keys: vec![self.jwk()],
        }
    }

    pub fn sign(&self, claims: &RunClaims) -> Result<String, Failure> {
        let header = JwtHeader {
            alg: "EdDSA".into(),
            typ: "JWT".into(),
            kid: self.node_id.clone(),
        };
        let header_json = serde_json::to_vec(&header).map_err(|_| Failure::Storage)?;
        let payload_json = serde_json::to_vec(claims).map_err(|_| Failure::Storage)?;
        let header_b64 = ids::base64url_encode(&header_json);
        let payload_b64 = ids::base64url_encode(&payload_json);
        let signing_input = format!("{header_b64}.{payload_b64}");
        let sig = self.key.sign(signing_input.as_bytes());
        let sig_b64 = ids::base64url_encode(sig.as_ref());
        Ok(format!("{signing_input}.{sig_b64}"))
    }
}

pub fn verify_with_jwk(jwk: &Jwk, token: &str, now: i64) -> Result<RunClaims, &'static str> {
    let mut parts = token.split('.');
    let (Some(header_b64), Some(payload_b64), Some(sig_b64), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err("invalid JWT structure");
    };
    let header_bytes = ids::base64url_decode(header_b64).ok_or("invalid header encoding")?;
    let header: JwtHeader = serde_json::from_slice(&header_bytes).map_err(|_| "invalid header")?;
    if header.alg != "EdDSA" || header.kid != jwk.kid {
        return Err("algorithm or kid mismatch");
    }
    let pub_bytes = ids::base64url_decode(&jwk.x).ok_or("invalid jwk public key encoding")?;
    if pub_bytes.len() != 32 {
        return Err("invalid Ed25519 public key length");
    }
    let sig_bytes = ids::base64url_decode(sig_b64).ok_or("invalid signature encoding")?;
    let signing_input = format!("{header_b64}.{payload_b64}");
    UnparsedPublicKey::new(&ED25519, &pub_bytes)
        .verify(signing_input.as_bytes(), &sig_bytes)
        .map_err(|_| "invalid signature")?;
    let payload_bytes = ids::base64url_decode(payload_b64).ok_or("invalid payload encoding")?;
    let claims: RunClaims = serde_json::from_slice(&payload_bytes).map_err(|_| "invalid claims")?;
    if claims.aud != GATEWAY_AUDIENCE {
        return Err("audience mismatch");
    }
    if claims.exp <= now {
        return Err("token expired");
    }
    Ok(claims)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_claims(node_id: &str, exp: i64) -> RunClaims {
        RunClaims {
            iss: format!("agentcluster-node:{node_id}"),
            aud: GATEWAY_AUDIENCE.into(),
            sub: "run_test".into(),
            jti: ids::ulid("jti_"),
            iat: exp - 300,
            exp,
            node_id: node_id.into(),
            tenant_id: "ten_1".into(),
            workspace_id: "ws_1".into(),
            workspace_epoch: 2,
            instance_id: "inst_1".into(),
            run_id: "run_test".into(),
            user_id: Some("usr_alice".into()),
            task_id: Some("tsk_1".into()),
            agent_id: Some("agt_1".into()),
            blueprint_key: Some("bp_dev".into()),
            source_id: Some("openai-main".into()),
        }
    }

    #[test]
    fn ed25519_key_persists_and_verifies_run_jwt() {
        let dir = std::env::temp_dir().join(format!("ac-run-token-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let key_path = dir.join("node.key");

        let signer_a = NodeSigner::load_or_generate("nixos-01".into(), &key_path).unwrap();
        let signer_b = NodeSigner::load_or_generate("nixos-01".into(), &key_path).unwrap();
        assert_eq!(signer_a.jwk(), signer_b.jwk());

        let now = ids::now_secs();
        let claims = sample_claims("nixos-01", now + 600);
        let jwt = signer_a.sign(&claims).unwrap();
        let verified = verify_with_jwk(&signer_b.jwk(), &jwt, now).unwrap();
        assert_eq!(verified, claims);

        // Wrong kid rejected.
        let mut wrong_jwk = signer_b.jwk();
        wrong_jwk.kid = "nixos-02".into();
        assert_eq!(
            verify_with_jwk(&wrong_jwk, &jwt, now).unwrap_err(),
            "algorithm or kid mismatch"
        );

        // Tampered payload rejected.
        let mut parts = jwt.split('.').map(str::to_owned).collect::<Vec<_>>();
        parts[1] = ids::base64url_encode(b"{\"tampered\":true}");
        assert_eq!(
            verify_with_jwk(&signer_b.jwk(), &parts.join("."), now).unwrap_err(),
            "invalid signature"
        );

        // Expired token rejected.
        assert_eq!(
            verify_with_jwk(&signer_b.jwk(), &jwt, now + 601).unwrap_err(),
            "token expired"
        );

        fs::remove_dir_all(&dir).unwrap();
    }
}
