//! EdDSA (Ed25519) bearer tokens for the relay pull API. One token per HTTP
//! request: the relay rejects a replayed `jti`, so a token is never reused,
//! not even for a retry of the same request.
use anyhow::{Context, Result, bail, ensure};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use ring::{
    rand::{SecureRandom, SystemRandom},
    signature::{Ed25519KeyPair, KeyPair},
};
use std::{fmt, path::Path};

/// The relay accepts `exp - iat <= 60`; 45 s leaves room for clock skew.
pub const LIFETIME_S: i64 = 45;
const HEADER: &str = r#"{"alg":"EdDSA","typ":"JWT"}"#;

pub struct Signer {
    key: Ed25519KeyPair,
    random: SystemRandom,
}

impl fmt::Debug for Signer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Signer(redacted)")
    }
}

impl Signer {
    /// An unencrypted PKCS#8 `PRIVATE KEY` PEM, as `openssl genpkey -algorithm
    /// ed25519` writes it (v1) or with the public key included (v2). Errors
    /// never quote the file.
    pub fn from_pem(text: &str) -> Result<Self> {
        let text = text.trim();
        let body = text
            .strip_prefix("-----BEGIN PRIVATE KEY-----")
            .and_then(|rest| rest.strip_suffix("-----END PRIVATE KEY-----"))
            .context("expected one unencrypted PKCS#8 PEM block (BEGIN PRIVATE KEY)")?;
        let base64: String = body.split_whitespace().collect();
        let der = STANDARD
            .decode(base64)
            .ok()
            .context("PEM body is not base64")?;
        let key = Ed25519KeyPair::from_pkcs8_maybe_unchecked(&der)
            .ok()
            .context("PEM is not an Ed25519 PKCS#8 private key")?;
        Ok(Self {
            key,
            random: SystemRandom::new(),
        })
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("relay key {} is not readable", path.display()))?;
        Self::from_pem(&text).with_context(|| format!("relay key {}", path.display()))
    }

    pub fn public_key(&self) -> &[u8] {
        self.key.public_key().as_ref()
    }

    /// `base64url(header).base64url(claims).base64url(signature)`, unpadded.
    pub fn mint(&self, now_s: i64) -> Result<String> {
        let claims = serde_json::json!({
            "iat": now_s,
            "exp": now_s + LIFETIME_S,
            "jti": self.uuid_v4()?,
        });
        let message = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(HEADER),
            URL_SAFE_NO_PAD.encode(claims.to_string())
        );
        let signature = self.key.sign(message.as_bytes());
        Ok(format!(
            "{message}.{}",
            URL_SAFE_NO_PAD.encode(signature.as_ref())
        ))
    }

    /// Random v4 UUID from the OS CSPRNG.
    pub fn uuid_v4(&self) -> Result<String> {
        let mut bytes = [0u8; 16];
        if self.random.fill(&mut bytes).is_err() {
            bail!("system random source failed");
        }
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        Ok(format!(
            "{}-{}-{}-{}-{}",
            &hex[0..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..32]
        ))
    }

    /// Random bits for backoff jitter.
    pub fn seed(&self) -> u64 {
        let mut bytes = [0u8; 8];
        let _ = self.random.fill(&mut bytes);
        u64::from_le_bytes(bytes)
    }
}

/// Decode and verify a token the way the relay does, for tests and the mock relay.
pub fn verify(token: &str, public_key: &[u8], now_s: i64) -> Result<serde_json::Value> {
    let parts: Vec<&str> = token.split('.').collect();
    ensure!(parts.len() == 3, "token needs three parts");
    for part in &parts {
        ensure!(
            !part.contains('=') && !part.contains('+') && !part.contains('/'),
            "token parts must be unpadded base64url"
        );
    }
    let header: serde_json::Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0])?)?;
    ensure!(
        header == serde_json::json!({"alg": "EdDSA", "typ": "JWT"}),
        "header {header}"
    );
    let signature = URL_SAFE_NO_PAD.decode(parts[2])?;
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, public_key)
        .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &signature)
        .ok()
        .context("bad signature")?;
    let claims: serde_json::Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1])?)?;
    let iat = claims["iat"].as_i64().context("iat must be an integer")?;
    let exp = claims["exp"].as_i64().context("exp must be an integer")?;
    let jti = claims["jti"].as_str().context("jti must be a string")?;
    ensure!(
        exp > iat && exp - iat <= 60,
        "exp must follow iat within 60 s"
    );
    ensure!(iat <= now_s + 30, "iat in the future");
    ensure!(exp > now_s, "expired");
    ensure!(!jti.is_empty() && jti.len() <= 256, "jti length");
    Ok(claims)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// RFC 8410 §10.3 example key (a published test vector, not a secret).
    const RFC8410: &str = "-----BEGIN PRIVATE KEY-----\nMC4CAQAwBQYDK2VwBCIEINTuctv5E1hK1bbY8fdp+K06/nwoy/HU++CXqI9EdVhC\n-----END PRIVATE KEY-----\n";
    const RFC8410_PUBLIC: &str = "MCowBQYDK2VwAyEAGb9ECWmEzf6FQbrBZ9w7lshQhqowtrbLDFw4rXAxZuE=";

    fn spki_key(spki: &str) -> Vec<u8> {
        // The last 32 bytes of an Ed25519 SubjectPublicKeyInfo are the key.
        let der = STANDARD.decode(spki).unwrap();
        der[der.len() - 32..].to_vec()
    }

    #[test]
    fn parses_openssl_v1_pem_and_matches_rfc_public_key() {
        let signer = Signer::from_pem(RFC8410).unwrap();
        assert_eq!(signer.public_key(), spki_key(RFC8410_PUBLIC));
        // CRLF and indentation are tolerated.
        let crlf = RFC8410.replace('\n', "\r\n  ");
        assert_eq!(
            Signer::from_pem(&crlf).unwrap().public_key(),
            signer.public_key()
        );
    }

    #[test]
    fn rejects_other_key_formats_without_quoting_them() {
        let encrypted = RFC8410.replace("PRIVATE KEY", "ENCRYPTED PRIVATE KEY");
        let ec = "-----BEGIN PRIVATE KEY-----\nMIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgBYGdOXOlGkMCqu7B\n-----END PRIVATE KEY-----\n";
        for text in [
            "",
            "not a key",
            encrypted.as_str(),
            "-----BEGIN PRIVATE KEY-----\n!!!!\n-----END PRIVATE KEY-----",
            ec,
        ] {
            let error = format!("{:#}", Signer::from_pem(text).unwrap_err());
            assert!(
                !error.contains("MC4CAQ") && !error.contains("MIGHAg"),
                "{error}"
            );
        }
        assert_eq!(
            format!("{:?}", Signer::from_pem(RFC8410).unwrap()),
            "Signer(redacted)"
        );
    }

    #[test]
    fn token_format_claims_and_signature() {
        let signer = Signer::from_pem(RFC8410).unwrap();
        let now = 1_766_000_000;
        let token = signer.mint(now).unwrap();
        let parts: Vec<&str> = token.split('.').collect();
        assert_eq!(parts.len(), 3);
        assert_eq!(
            URL_SAFE_NO_PAD.decode(parts[0]).unwrap(),
            br#"{"alg":"EdDSA","typ":"JWT"}"#
        );
        assert_eq!(URL_SAFE_NO_PAD.decode(parts[2]).unwrap().len(), 64);
        let claims = verify(&token, signer.public_key(), now).unwrap();
        assert_eq!(claims["iat"], now);
        assert_eq!(claims["exp"], now + 45);
        assert_eq!(claims.as_object().unwrap().len(), 3, "{claims}");
        assert!(claims.get("kid").is_none());
        let jti = claims["jti"].as_str().unwrap();
        assert_eq!(jti.len(), 36);
        assert_eq!(&jti[14..15], "4");
        assert!(matches!(&jti[19..20], "8" | "9" | "a" | "b"));
        // A different key or a tampered claim fails verification.
        let other = Signer::from_pem(&ring_pem()).unwrap();
        assert!(verify(&token, other.public_key(), now).is_err());
        let forged = format!(
            "{}.{}.{}",
            parts[0],
            URL_SAFE_NO_PAD.encode(format!(r#"{{"iat":{now},"exp":{},"jti":"x"}}"#, now + 45)),
            parts[2]
        );
        assert!(verify(&forged, signer.public_key(), now).is_err());
        // Expired 45 s later.
        assert!(verify(&token, signer.public_key(), now + 45).is_err());
    }

    #[test]
    fn every_token_has_a_fresh_jti() {
        let signer = Signer::from_pem(RFC8410).unwrap();
        let ids: std::collections::HashSet<String> = (0..200)
            .map(|_| {
                verify(&signer.mint(100).unwrap(), signer.public_key(), 100).unwrap()["jti"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        assert_eq!(ids.len(), 200);
    }

    /// A v2 PKCS#8 key from ring, PEM-encoded.
    pub fn ring_pem() -> String {
        let der = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        format!(
            "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
            STANDARD.encode(der.as_ref())
        )
    }
}
