//! Machine join invite tokens (`packages/core/src/machine/join.ts`).

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::identity::{KEY_BYTES, SEED_BYTES};

const PREFIX: &str = "ocjoin_";
const MAX_LENGTH: usize = 4_096;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Reach {
    Url {
        url: String,
    },
    Iroh {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        relays: Option<Vec<String>>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinValue {
    pub home: [u8; KEY_BYTES],
    pub secret: [u8; SEED_BYTES],
    pub expires: i64,
    pub reach: Vec<Reach>,
}

pub fn encode(value: &JoinValue) -> String {
    let payload = json!({
        "v": 1,
        "home": URL_SAFE_NO_PAD.encode(value.home),
        "secret": URL_SAFE_NO_PAD.encode(value.secret),
        "expires": value.expires,
        "reach": value.reach,
    });
    let json_bytes = serde_json::to_vec(&payload).expect("valid join JSON");
    format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(json_bytes))
}

pub fn decode(text: &str) -> Option<JoinValue> {
    if text.len() > MAX_LENGTH {
        return None;
    }
    let encoded = text.strip_prefix(PREFIX)?;
    let bytes = URL_SAFE_NO_PAD.decode(encoded).ok()?;
    // Canonical check rejects trailing bits or unnormalized padding.
    if URL_SAFE_NO_PAD.encode(&bytes) != encoded {
        return None;
    }
    let v: Value = serde_json::from_slice(&bytes).ok()?;
    let obj = v.as_object()?;
    if obj.get("v").and_then(Value::as_i64) != Some(1) {
        return None;
    }
    let home_b64 = obj.get("home").and_then(Value::as_str)?;
    let secret_b64 = obj.get("secret").and_then(Value::as_str)?;
    let home_vec = URL_SAFE_NO_PAD.decode(home_b64).ok()?;
    let secret_vec = URL_SAFE_NO_PAD.decode(secret_b64).ok()?;
    if home_vec.len() != KEY_BYTES || secret_vec.len() != SEED_BYTES {
        return None;
    }
    let expires = obj.get("expires").and_then(Value::as_i64)?;
    if expires < 0 {
        return None;
    }
    let reach_arr = obj.get("reach").and_then(Value::as_array)?;
    let reach = reach_arr
        .iter()
        .filter_map(|item| serde_json::from_value::<Reach>(item.clone()).ok())
        .collect();
    let mut home = [0u8; KEY_BYTES];
    let mut secret = [0u8; SEED_BYTES];
    home.copy_from_slice(&home_vec);
    secret.copy_from_slice(&secret_vec);
    Some(JoinValue {
        home,
        secret,
        expires,
        reach,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_string_encodes_decodes_and_drops_unknown_reach() {
        let value = JoinValue {
            home: [7u8; 32],
            secret: [9u8; 32],
            expires: 1_700_000_000_000,
            reach: vec![
                Reach::Url {
                    url: "http://127.0.0.1:4096".into(),
                },
                Reach::Iroh { relays: None },
            ],
        };
        let encoded = encode(&value);
        assert!(encoded.starts_with("ocjoin_"));
        assert_eq!(decode(&encoded), Some(value.clone()));
        assert!(decode("bad_prefix").is_none());
        assert!(decode(&format!("{encoded}==")).is_none());

        let with_unknown = format!(
            "{PREFIX}{}",
            URL_SAFE_NO_PAD.encode(
                serde_json::to_vec(&json!({
                    "v": 1,
                    "home": URL_SAFE_NO_PAD.encode(value.home),
                    "secret": URL_SAFE_NO_PAD.encode(value.secret),
                    "expires": value.expires,
                    "reach": [{ "type": "future", "port": 1 }, { "type": "iroh" }]
                }))
                .unwrap()
            )
        );
        assert_eq!(
            decode(&with_unknown).unwrap().reach,
            vec![Reach::Iroh { relays: None }]
        );
    }
}
