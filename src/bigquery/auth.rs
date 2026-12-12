//! A service-account key turned into an OAuth access token: a JWT signed
//! with RS256, exchanged at Google's token endpoint.

use anyhow::{Result, anyhow};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rustls::SignatureScheme;

use super::config::ServiceAccountKey;

/// Google's token endpoint, the JWT's audience. The key's own `token_uri`
/// is not followed.
pub const TOKEN_ENDPOINT: &str = "https://oauth2.googleapis.com/token";
/// The only scope asked for: Google refuses writes with its tokens.
pub const SCOPE: &str = "https://www.googleapis.com/auth/bigquery.readonly";
/// Google's limit on a JWT's lifetime.
const LIFETIME_SECS: u64 = 3600;

/// The signed JWT for `now` (seconds since the epoch).
pub fn jwt(key: &ServiceAccountKey, now: u64) -> Result<String> {
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
    let claims = serde_json::json!({
        "iss": key.client_email,
        "scope": SCOPE,
        "aud": TOKEN_ENDPOINT,
        "iat": now,
        "exp": now + LIFETIME_SECS,
    });
    let claims = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims)?);
    let input = format!("{header}.{claims}");
    let signer = key
        .signer
        .choose_scheme(&[SignatureScheme::RSA_PKCS1_SHA256])
        .ok_or_else(|| anyhow!("the service-account key cannot sign with RS256"))?;
    let signature = signer
        .sign(input.as_bytes())
        .map_err(|_| anyhow!("the service-account key could not sign the token request"))?;
    Ok(format!("{input}.{}", URL_SAFE_NO_PAD.encode(signature)))
}

#[cfg(test)]
mod tests {
    use aws_lc_rs::signature::{KeyPair as _, RSA_PKCS1_2048_8192_SHA256, UnparsedPublicKey};

    use super::*;
    use crate::bigquery::config::tests::test_key;

    #[test]
    fn the_jwt_is_signed_by_the_key_with_the_readonly_scope() {
        let (json, pair) = test_key();
        let key = ServiceAccountKey::from_json(&json).unwrap();
        let token = jwt(&key, 1_765_000_000).unwrap();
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
                "iss": "catalog@acme-shop.iam.gserviceaccount.com",
                "scope": "https://www.googleapis.com/auth/bigquery.readonly",
                "aud": "https://oauth2.googleapis.com/token",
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
