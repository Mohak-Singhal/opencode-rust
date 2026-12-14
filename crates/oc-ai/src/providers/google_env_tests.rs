//! v2.4.6 `fix(ai): read GEMINI_API_KEY for Google` (#68544): `providers/google.ts:27` looks the key up in
//! `GOOGLE_GENERATIVE_AI_API_KEY`, then `GEMINI_API_KEY`, then `GOOGLE_API_KEY`, for every Google API.

use crate::route::auth::Credential;

/// The env names of a credential chain, in lookup order.
fn env_names(c: &Credential) -> Vec<String> {
    match c {
        Credential::Env(name) => vec![name.clone()],
        Credential::OrElse(a, b) => {
            let mut out = env_names(a);
            out.extend(env_names(b));
            out
        }
        _ => vec![],
    }
}

#[test]
fn google_reads_gemini_and_google_api_key_after_the_generative_ai_key() {
    assert_eq!(
        super::GOOGLE_API_KEY_ENV,
        &[
            "GOOGLE_GENERATIVE_AI_API_KEY",
            "GEMINI_API_KEY",
            "GOOGLE_API_KEY"
        ]
    );
    let chain = crate::route::auth::key_credential(None, super::GOOGLE_API_KEY_ENV);
    assert_eq!(
        env_names(&chain),
        vec![
            "GOOGLE_GENERATIVE_AI_API_KEY",
            "GEMINI_API_KEY",
            "GOOGLE_API_KEY"
        ]
    );
}
