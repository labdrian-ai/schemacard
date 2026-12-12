//! Key-pair authentication: a JWT signed with RS256 that names the account,
//! the user and the public key's fingerprint.

use anyhow::{Result, anyhow};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rustls::SignatureScheme;

use super::config::{PrivateKey, SnowflakeConfig};

/// Snowflake's limit on a JWT's lifetime.
const LIFETIME_SECS: u64 = 3600;

/// The signed JWT for `now` (seconds since the epoch).
pub fn jwt(cfg: &SnowflakeConfig, key: &PrivateKey, now: u64) -> Result<String> {
    let qualified = format!("{}.{}", cfg.jwt_account(), cfg.user.to_ascii_uppercase());
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
    let claims = serde_json::json!({
        "iss": format!("{qualified}.{}", key.fingerprint),
        "sub": qualified,
        "iat": now,
        "exp": now + LIFETIME_SECS,
    });
    let claims = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims)?);
    let input = format!("{header}.{claims}");
    let signer = key
        .signer
        .choose_scheme(&[SignatureScheme::RSA_PKCS1_SHA256])
        .ok_or_else(|| anyhow!("the private key cannot sign with RS256"))?;
    let signature = signer
        .sign(input.as_bytes())
        .map_err(|_| anyhow!("the private key could not sign the token"))?;
    Ok(format!("{input}.{}", URL_SAFE_NO_PAD.encode(signature)))
}

#[cfg(test)]
mod tests {
    use aws_lc_rs::signature::{KeyPair as _, RSA_PKCS1_2048_8192_SHA256, UnparsedPublicKey};

    use super::*;
    use crate::snowflake::config::Auth;
    use crate::snowflake::config::tests::{b64, test_key};

    #[test]
    fn the_jwt_names_account_user_and_fingerprint_and_is_signed() {
        let (pem, pair, fingerprint) = test_key();
        let cfg = SnowflakeConfig::parse(&format!(
            "snowflake://xy12345.us-east-1?user=catalog_ro&private_key={}",
            b64(&pem)
        ))
        .unwrap();
        let Auth::Key(key) = &cfg.auth else {
            panic!("not a key")
        };
        let token = jwt(&cfg, key, 1_765_000_000).unwrap();
        let parts: Vec<&str> = token.split('.').collect();
        assert_eq!(parts.len(), 3);
        let header: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0]).unwrap()).unwrap();
        assert_eq!(header, serde_json::json!({"alg": "RS256", "typ": "JWT"}));
        let claims: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
        assert_eq!(
            claims,
            serde_json::json!({
                "iss": format!("XY12345.CATALOG_RO.{fingerprint}"),
                "sub": "XY12345.CATALOG_RO",
                "iat": 1_765_000_000u64,
                "exp": 1_765_003_600u64,
            })
        );
        let signature = URL_SAFE_NO_PAD.decode(parts[2]).unwrap();
        let public =
            UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, pair.public_key().as_ref());
        public
            .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &signature)
            .unwrap();
        assert!(public.verify(b"other", &signature).is_err());
    }
}
