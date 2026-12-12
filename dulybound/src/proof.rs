//! Checking a request an agent signed with its own key.
//!
//! The agent has no session here. It proves itself with the request proof
//! the registry API already defines (registry-api-v1 §4.4,
//! `browserid-registry-proof-v1`), which `browserid_agent::manager::request_proof`
//! and the JS SDK both make: a compact JWS by the agent's key over
//! `{ htm, htu, iat, jti, bh }`, `bh` the base64url SHA-256 of the bytes the
//! proof covers.

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use browserid_core::chain::object_hash;
use browserid_core::PublicKey;
use serde_json::Value;

const TYP: &str = "browserid-registry-proof-v1";
/// How far a proof's `iat` may be from this server's clock.
pub const MAX_SKEW_SECS: i64 = 300;

/// Verify `proof` as made by `key` for `method` on `htu`, over `covered`.
/// The error is a detail for the log, never shown.
pub fn verify(proof: &str, key: &PublicKey, method: &str, htu: &str, covered: &str) -> Result<(), String> {
    let parts: Vec<&str> = proof.split('.').collect();
    let [header_b64, claims_b64, signature_b64] = parts.as_slice() else {
        return Err("not a compact JWS".into());
    };
    let decode = |part: &str, what: &str| -> Result<Value, String> {
        let bytes = B64.decode(part).map_err(|e| format!("{what}: {e}"))?;
        serde_json::from_slice(&bytes).map_err(|e| format!("{what}: {e}"))
    };
    let header = decode(header_b64, "header")?;
    let claims = decode(claims_b64, "claims")?;
    if header["typ"] != TYP {
        return Err("wrong typ".into());
    }
    if header["alg"] != key.algorithm().jws_alg() {
        return Err("wrong alg".into());
    }
    if header["kid"] != key.kid().as_str() {
        return Err("kid does not name the agent's key".into());
    }
    let signature = B64.decode(signature_b64).map_err(|e| format!("signature: {e}"))?;
    key.verify(format!("{header_b64}.{claims_b64}").as_bytes(), &signature)
        .map_err(|_| "bad signature".to_string())?;
    if claims["htm"] != method {
        return Err("wrong htm".into());
    }
    if claims["htu"] != htu {
        return Err(format!("htu is {}, not {htu}", claims["htu"]));
    }
    let iat = claims["iat"].as_i64().ok_or("no iat")?;
    if (iat - chrono::Utc::now().timestamp()).abs() > MAX_SKEW_SECS {
        return Err("iat is too far from now".into());
    }
    if claims["bh"].as_str() != Some(object_hash(covered).trim_start_matches("sha256:")) {
        return Err("bh does not cover these bytes".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use browserid_agent::manager::request_proof;
    use browserid_core::KeyPair;

    #[test]
    fn a_proof_is_for_one_key_one_address_and_one_body() {
        let (key, other) = (KeyPair::generate(), KeyPair::generate());
        let htu = "https://dulybound.test/api/agents/credentials";
        let proof = request_proof(&key, "POST", htu, Some("{\"a\":1}"));
        assert_eq!(verify(&proof, &key.public_key(), "POST", htu, "{\"a\":1}"), Ok(()));
        assert!(verify(&proof, &other.public_key(), "POST", htu, "{\"a\":1}").is_err());
        assert!(verify(&proof, &key.public_key(), "POST", htu, "{\"a\":2}").is_err());
        assert!(verify(&proof, &key.public_key(), "GET", htu, "{\"a\":1}").is_err());
        assert!(verify(&proof, &key.public_key(), "POST", "https://dulybound.test/api/connect/poll", "{\"a\":1}").is_err());
        assert!(verify("not.a.proof", &key.public_key(), "POST", htu, "{\"a\":1}").is_err());
        assert!(verify("", &key.public_key(), "POST", htu, "").is_err());
    }
}
