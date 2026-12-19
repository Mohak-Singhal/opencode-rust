# OpenCode Rust v2.6.3 — Provider Parity Matrix (Phase 6)

Upstream pinned: `v2.6.3` (`af61279cc079a90a911258eea4d20790a4ad2ac7`), local reference
`/home/fefora/oc-ref-263` (Fedora). Rust workspace: `/home/fefora/oc-port`, version `2.6.3`.

Classification key: **VERIFIED** = implemented and covered by a test in this phase or a
pre-existing `oc-ai` test; **PARTIAL** = implemented with a documented gap; **MISSING** =
upstream entrypoint/protocol absent in Rust; **INTENTIONALLY DIFFERENT** = deliberate,
documented divergence (no quota bypass); **NOT TESTED** = implemented, no live/mock evidence
this phase. Live paid requests were not made; real free-tier requests were not made either
(no credentials were available in the isolated test HOME), see the acceptance doc.

## How discovery, streaming, tools, limits and pricing work (both codebases)

- **Model discovery**: the bundled models.dev snapshot
  (`packages/core/src/models-dev/snapshot.txt` upstream;
  `assets/models-dev/snapshot.txt` in Rust, embedded via `oc-ai`) plus a remote
  snapshot refresh (`crates/oc-ai/src/catalog/models_dev/service.rs`). Per-model
  `api` entries name an `@opencode/ai/providers/*` package (`sdk.opencodeai`),
  a base URL, capabilities (tools supported/strict/choice/freeform/updates,
  reasoning efforts, cache, structured output, temperature/topP), `limit`
  (context/input/output) and `cost` (per-modality prices, cache read/write,
  overrides/multipliers). Rust carries the same fields through
  `crates/oc-ai/src/catalog/models_dev/decode.rs` / `normalize.rs`.
- **Streaming / tool calling / context enforcement**: these are properties of the
  per-API *protocol* (`crates/oc-ai/src/protocols/*`: openai-chat, openai-responses,
  anthropic-messages, gemini, google-interactions, mistral-chat, bedrock-converse,
  cohere-chat, open-responses, …), selected by the model's recommended API.
  Context limits are catalog metadata enforced by the session/compaction layer,
  not by the provider package. Both codebases share this shape.
- **Quota / errors / retry**: HTTP status + `Retry-After` handling lives in the
  route/retry layer (`crates/oc-ai/src/retry.rs`: rate-limit and provider-internal
  errors read `retry_after_ms`, capped). Provider-specific quota copy exists only
  where upstream defines it (Google AI Plan, below). No provider quota is bypassed
  or circumvented anywhere in Rust; limits are whatever the provider enforces for
  the *presented credential* (account, OAuth client and endpoint dependent — the
  same account does **not** guarantee identical limits across clients/endpoints).

## A. Native provider packages (`packages/ai/src/providers/*.ts`, 38 providers, 131 generated entrypoints)

Upstream `GENERATED_PROVIDER_PACKAGES` (`packages/core/src/provider-packages.generated.ts`)
lists 131 entrypoints with auth kinds: `api-key` 111, `access-token` 13, `sigv4` 5,
`auth-token` 2. Rust dispatch: `language_model`
(`crates/oc-ai/src/providers/mod.rs`) for language APIs and
`crates/oc-ai/src/providers/media/{image,decision,speech,transcription,video}.rs`
for media APIs; loadable packages are enumerated in
`crates/oc-ai/src/catalog/types/packages.rs` (`BUILTIN_PACKAGES` chat list,
`CATALOG_PACKAGES` full list).

| Provider | Auth (upstream generated spec) | APIs (upstream) | Rust entrypoint(s) | Class |
|---|---|---|---|---|
| alibaba | api-key | chat-completions, messages, responses, openai-embeddings, alibaba-images | `alibaba/chat\|messages\|responses`, `alibaba/images`, embeddings via catalog | VERIFIED |
| amazon-bedrock | sigv4 | converse, responses, chat-completions, messages (+ mantle) | `amazon-bedrock`, `amazon-bedrock/mantle[/chat\|/messages\|/responses]` | VERIFIED |
| anthropic | auth-token | messages | `anthropic` | VERIFIED |
| anthropic-compatible | auth-token | messages | `anthropic-compatible` | VERIFIED |
| assemblyai | api-key (raw `authorization`, `ASSEMBLYAI_API_KEY`) | transcription only | — no `AssemblyAITranscription` protocol in Rust (`TranscriptionProtocol` = OpenAI/Deepgram/Google only) | **MISSING** |
| azure | api-key | responses, chat-completions, messages, openai-embeddings, openai-images | `azure`, `azure/chat`, `azure/messages`, `azure/images`, embeddings | VERIFIED |
| baseten | api-key | chat-completions, baseten-system-one (decisions) | `baseten`, `baseten/decisions` | VERIFIED |
| byteplus | api-key | seedance-video | `byteplus/videos` | VERIFIED |
| cartesia | api-key | speech only | — no `CartesiaSpeech` protocol in Rust (`SpeechProtocol` = OpenAI/Xai/Google only) | **MISSING** |
| cerebras | api-key | chat-completions | `cerebras` | VERIFIED |
| cloudflare-ai-gateway | api-key | chat-completions, cloudflare-run-decisions | `cloudflare-ai-gateway`, `…/decisions` | VERIFIED |
| cloudflare-workers-ai | api-key | chat-completions, cloudflare-run-decisions, cloudflare-workers-ai-images | `cloudflare-workers-ai`, `…/decisions`, `…/images` | VERIFIED |
| cohere | api-key | cohere-chat, chat-completions, openai-embeddings | `cohere`, `cohere/chat`, embeddings | VERIFIED |
| deepgram | api-key (`Token` scheme) | deepgram-transcription | `deepgram/transcriptions` | VERIFIED |
| deepinfra | api-key | chat-completions (/openai suffix), openai-embeddings, openai-images (`image` field) | `deepinfra`, `deepinfra/embeddings`, **`deepinfra/images` (added Phase 6)** | VERIFIED (fixed) |
| deepseek | api-key | chat-completions | `deepseek` | VERIFIED |
| digitalocean | api-key | chat-completions, responses, openai-embeddings, openai-images, system-one | `digitalocean`, `digitalocean/responses`, `…/images`, `…/decisions`, embeddings | VERIFIED |
| elevenlabs | api-key (`xi-api-key`) | speech, transcription | — no `ElevenLabsSpeech`/`ElevenLabsTranscription` protocol in Rust | **MISSING** |
| fireworks | api-key | chat-completions, openai-embeddings | `fireworks`, embeddings | VERIFIED |
| google | api-key (`x-goog-api-key`) | generate-content, interactions, google-images, **interactions-images**, google-interactions-video, google-speech, google-transcription, google-embed-content, google-decisions | `google`, `google/interactions`, `google/images`, `google/videos`, `google/decisions`, `google/speech`, `google/transcriptions`, embeddings. **No `google/interactions-images` protocol** (upstream snapshot models that name it fall back to `google/images` generateContent in the Rust snapshot) | PARTIAL |
| google-vertex | access-token | generate-content, interactions, **interactions-images**, messages, chat-completions, responses, mistral-chat, google-images, speech, transcription, embeddings | `google-vertex[/gemini\|/interactions\|/messages\|/chat\|/responses\|/mistral]`, `google-vertex/images`, speech/transcriptions, embeddings. No interactions-images protocol (as above) | PARTIAL |
| groq | api-key | chat-completions | `groq` | VERIFIED |
| meta | api-key | chat-completions, messages, responses, meta-images, meta-video | `meta/chat\|messages\|responses`, `meta/images`, `meta/videos` | VERIFIED |
| minimax | api-key | chat-completions, messages, responses, minimax-images, minimax-video | `minimax/chat\|messages\|responses`, `minimax/images`, `minimax/videos` | VERIFIED |
| mistral | api-key | mistral-chat | `mistral` | VERIFIED |
| moonshotai | api-key | chat-completions, messages, responses | `moonshot/chat\|messages\|responses` | VERIFIED |
| openai | api-key | responses, chat-completions, openai-images, openai-speech, openai-transcription, openai-embeddings, **openai-decisions** | `openai`, `openai/chat`, `openai/images`, `openai/speech`, `openai/transcriptions`, embeddings, **`openai/decisions` (added Phase 6)** | VERIFIED (fixed) |
| openai-compatible | api-key | chat-completions, responses, openai-images, speech, transcription, embeddings, system-one (decisions) | `openai-compatible`, `…/responses`, `…/images`, `…/decisions`, `…/speech`, `…/transcriptions`, embeddings | VERIFIED |
| opencode | api-key (`OPENCODE_API_KEY`, `"public"` keyless for free models) | language (chat/messages/responses/gemini/interactions/mistral over `opencode.ai/inference/*`), images, video, speech, transcription, system-one + openai decisions | Per-API packages in the snapshot (`anthropic`, `openai`, `openai-compatible`, `google`, `mistral`, `opencode/decisions`, `opencode/speech`, `opencode/transcriptions`, …) — i.e. the bundled-catalog route upstream also uses for bundled models. The standalone `@opencode/ai/providers/opencode` root entrypoint (arbitrary model IDs routed by the bundled `catalog/opencode.json`) is **not** a Rust package: naming it directly in config does not resolve | PARTIAL |
| openrouter | api-key | chat-completions, responses, openai-images, openrouter-video, openai-embeddings, system-one | `openrouter`, `openrouter/responses`, `…/images`, `…/decisions`, `…/videos`, embeddings | VERIFIED |
| togetherai | api-key | chat-completions | `togetherai` | VERIFIED |
| typesafe-ai | api-key | system-one (decisions) | `typesafe-ai/decisions` | VERIFIED |
| venice | api-key | chat-completions, responses | `venice`, `venice/responses` | VERIFIED |
| vercel-ai-gateway | api-key | chat-completions, messages, responses, openai-images, openai-embeddings, openai-decisions | `vercel-ai-gateway[/chat\|/messages\|/responses]`, `…/images`, `…/decisions`, embeddings | VERIFIED |
| volcengine | api-key | seedance-video | `volcengine/videos` | VERIFIED |
| xai | api-key | responses, xai-images, xai-speech, xai-video | `xai`, `xai/images`, `xai/speech`, `xai/videos` | VERIFIED |
| zai | api-key | chat-completions, zai-images | `zai`, `zai/chat`, `zai/images` | VERIFIED |
| zai-coding-plan | api-key | chat-completions, messages, responses | `zai-coding-plan[/chat\|/messages\|/responses]` | VERIFIED |

Non-native gateway packages with no upstream `@opencode/ai` counterpart but present
in Rust for configured-provider parity: `bifrost`, `kong`, `portkey`
(`crates/oc-ai/src/providers/proxy_gateways.rs`) — upstream implements these as core
plugins instead (§B). Class: VERIFIED (Rust-side tests exist).

Remaining generated-entrypoint delta after Phase 6 fixes: exactly 3 of upstream's
131 generated packages are absent from Rust `CATALOG_PACKAGES` —
`google/interactions-images`, `google-vertex/interactions-images`, `opencode`
(root). The three media-only providers assemblyai/cartesia/elevenlabs have no
generated catalog entries upstream either (they are package-only entrypoints);
Rust lacks their protocols entirely (above).

## B. Core provider plugins and integrations (`packages/core/src/plugin/provider/*.ts` → Rust)

Generic auth for every snapshot provider: `key` ("Manually enter API Key") and
`env` (the provider's `env` list from the snapshot) methods
(upstream `plugin/models-dev.ts`; Rust `ModelsDevPlugin` + integration env
resolution in `crates/oc-ai/src/credentials/integration/`). Credential storage:
SQLite `credential` table with `active` selection semantics, events
`credential.updated`/`credential.switched`
(`crates/oc-ai/src/credentials/store.rs`); the database file is owner-only
(`0o600`, `crates/oc-storage/src/db.rs`). Logout = connection removal, which
revokes remotely first when the method supports it and always deletes locally
(`remove_connection`, `crates/oc-ai/src/credentials/integration/resolve.rs`).

| Integration / plugin | Upstream auth | Rust | Notes on refresh / errors | Class |
|---|---|---|---|---|
| amazon-bedrock | env `AWS_BEARER_TOKEN_BEDROCK`, key, external (AWS profile) | env/key/external in catalog/credentials | SigV4 signing in `route/auth` | VERIFIED |
| azure | env (`AZURE_API_KEY`, …), key, external (Azure CLI / Entra) | same | — | VERIFIED |
| bifrost | key (virtual key), env | `proxy_gateways::bifrost` + key/env methods | — | VERIFIED |
| chatgpt (token sharing) | oauth `chatgpt-token-sharing` | `flows/chatgpt.rs` | forced refresh on 401 at the registry layer | VERIFIED |
| claude-agent | Claude Code subscription via local Claude installation | `oc-core` claude-agent sessions | isolated env, accounts probe | PARTIAL (NOT TESTED live this phase) |
| cloudflare-ai-gateway | key (gateway token) | key method + gateway package | — | VERIFIED |
| cloudflare-workers-ai | env (3 names), key | same | accountId form field | VERIFIED |
| databricks | env `DATABRICKS_TOKEN` (override) | `integration_env_override` | Claude models get anthropic cache format | VERIFIED |
| digitalocean | oauth `browser` | `flows/digitalocean.rs` | — | VERIFIED |
| github-copilot | oauth `device`, env `COPILOT_GITHUB_TOKEN`; key method removed | `flows/copilot.rs` + `catalog/copilot` model discovery | token exchange + Copilot model list refresh | VERIFIED |
| gitlab | oauth `pkce` (BYO client id/secret form) | `flows/gitlab.rs` | PKCE S256 (`credentials/pkce.rs`) | VERIFIED |
| google-ai-plan | oauth `google` (PKCE + loopback + DPoP), refresh, revoke | `flows/google_ai_plan.rs` + `catalog/google_ai_plan.rs` | **INTENTIONALLY DIFFERENT**: upstream embeds Google's allowlisted Desktop OAuth client id/secret; Rust requires operator-supplied `OPENCODE_GOOGLE_OAUTH_CLIENT_ID` (secret optional via `OPENCODE_GOOGLE_OAUTH_CLIENT_SECRET`) and rejects any other audience. No embedded third-party credential in Rust source/binary (verified by grep for the upstream client id/secret patterns — absent). DPoP proof, nonce/`invalid_dpop_proof` retries, scope check, reconsent-on-missing-refresh-token all mirror upstream. **Fixed Phase 6**: model list now includes `gemini-4-carbon` (upstream order hydrogen, neon, carbon, 3.5-flash-lite, flash-lite-latest) | INTENTIONALLY DIFFERENT (fixed model list) |
| google-vertex | env `GOOGLE_VERTEX_API_KEY`, external (gcloud ADC) | env/external (ADC in `protocols/cloud_env.rs`) | access-token auth kind | VERIFIED |
| kong | key (Kong API key), env | `proxy_gateways::kong` + key/env | — | VERIFIED |
| litellm | oauth `browser` (proxy ≥ v1.99.0), key, env | `flows/litellm.rs` + `catalog/litellm.rs` discovery | browser sign-in availability probe | VERIFIED |
| lmstudio | local keyless/configured | `catalog/local.rs` | — | VERIFIED |
| modal | configured | configured-provider handling | — | PARTIAL (NOT TESTED live) |
| neon | env `NEON_AI_GATEWAY_TOKEN` (override) | `integration_env_override` | — | VERIFIED |
| ollama | local keyless/configured | `catalog/local.rs` | — | VERIFIED |
| openai (Codex legacy) | oauth `chatgpt-browser`, `chatgpt-headless` (device) | `flows/codex.rs` | ChatGPT context caps, subscription model list, `gpt-6.3-astra` fallback entries | VERIFIED |
| opencode (Zen/console) | oauth `device` (OpenCode account), key (service account), env `OPENCODE_API_KEY`; keyless `"public"` free tier | `flows/console.rs`, `catalog/plugins.rs::OpencodeZen` | free models stay enabled keyless; paid models disabled without a real key; `OPENCODE_DISABLE_FREE_MODELS=1` hides them | VERIFIED |
| openrouter | key/env (attribution headers plugin) | attributed headers in `catalog/plugins.rs` | `gpt-5-chat-latest`/`openai/gpt-5-chat` aliases disabled | VERIFIED |
| poe | oauth `browser` (mints an expiring API key, scope `apikey:create`) | `flows/poe.rs` | expired-key message; no refresh (re-login) | VERIFIED |
| portkey | key, env | `proxy_gateways::portkey` + key/env | — | VERIFIED |
| sap-ai-core | configured | configured-provider handling | — | PARTIAL (NOT TESTED live) |
| snowflake-cortex | key (PAT, account form), env, oauth `browser` | `flows/snowflake.rs` | — | VERIFIED |
| vllm | local keyless/configured | `catalog/local.rs` | — | VERIFIED |
| xai | oauth `device` (SuperGrok), oauth `browser`, key | `flows/xai.rs` | — | VERIFIED |
| configured / dynamic / discovery / refresh / sdk-factory / gateway / credential-settings (framework plugins) | provider registration, model discovery refresh, credential settings plumbing | `catalog/{config,registry,resolve}.rs`, `credentials/integration/*` | snapshot refresh + `ProviderRefresh.onSwitch` equivalents | VERIFIED |

Google AI Plan quota handling (both codebases): per-minute burst 429s keep
headers and synthesize `Retry-After` (default 15s); monthly-allowance 429s and
zero-quota/unavailable 400/402/403s map to 402 with upstream's exact copy;
transient 503/504 gets two fixed retries (2s, 4s); 401 forces one token refresh
and replay. Rust pure halves: `quota_error_mapping`, `transient_retry_decision`
in `crates/oc-ai/src/catalog/google_ai_plan.rs` (unit-tested). These limits are
**per-user-quota endpoint** limits for the presenting Google account via the
configured OAuth client — not account-plan limits generally, and not identical
to API-key or first-party-client limits.

## C. models.dev catalog providers (336 after Phase 6 fix)

Upstream bundled snapshot: 336 providers, 11,139 models
(chat 9,735; image 395; video 251; embedding 247; speech 175; decision 151;
transcription 146; realtime 39). Rust bundled snapshot after Phase 6:
336 providers, 10,972 models (chat 9,739; image 396; video 251; embedding 247;
decision 152; transcription 148; realtime 39; **speech 0**).

- **Fixed Phase 6**: added the missing `respan` provider (24 chat models,
  `RESPAN_API_KEY`, `openai-compatible` at `https://gateway.respan.ai/v1`) and
  the `gpt-6.3-astra` chat model under `opencode`, `openai`, `openai-chatgpt`,
  `openai-codex` (all present upstream, absent in Rust before). Provider sets
  now match upstream exactly (336 = 336, empty symmetric difference).
- **PARTIAL — speech discovery**: upstream snapshot speech models (175) are
  absent from the Rust bundled snapshot, so speech models are not discoverable
  from the bundled catalog (realtime "voices" discovery exists instead;
  speech *transport* for openai/openai-compatible/opencode/xai/google works
  when a model is configured explicitly). Chat-model delta is small and mixed:
  21 chat models are upstream-only and 25 are Rust-only (both snapshots are
  independently refreshed from models.dev at different times; neither is a
  superset). See acceptance doc for exact lists.
- **Auth for catalog providers**: generic `key` + `env` methods from each
  provider's snapshot `env` list, overridable per integration (§B). No OAuth
  unless a core plugin replaces/augments the methods.
- **Refresh**: bundled snapshot is the offline fallback; the service fetches a
  newer snapshot at runtime (same precedence as upstream). Pricing/limits in
  the snapshot are metadata only — the provider enforces its own quotas.

## D. Free-model compatibility

| Surface | Behaviour (both) | Rust evidence | Class |
|---|---|---|---|
| OpenCode Zen (`opencode`) keyless free tier | Without `OPENCODE_API_KEY`, an active `opencode` connection, or a configured `apiKey`, the provider enables with the synthetic `"public"` key and every model with input price > 0 is disabled; zero-cost models remain selectable. `OPENCODE_DISABLE_FREE_MODELS=1\|true` hides zero-cost opencode/opencode-go models and prevents keyless enablement | `catalog/plugins.rs::OpencodeZen`, `free_models_disabled()`; registry `PREFERRED_FREE` ordering | VERIFIED |
| Preferred free models (default when only free models are available) | `big-pickle`, `deepseek-v4.1-flash-free`, `muse-spark-1.3-contributor-free` lead the enabled list | `catalog/registry.rs::PREFERRED_FREE` — identical list to upstream `model.ts` | VERIFIED |
| Zero-cost `opencode` chat models in snapshot | 59 chat models with text input/output price 0 in **both** snapshots, identical ID sets (incl. `muse-ember-1.1-free`, `glm-5-free`, `kimi-k2.5-free`, `deepseek-v4-flash-free`, `big-pickle`, `grok-code`, …). All declare tools supported | counted from both snapshot files this phase; `bundled_snapshot_has_muse_ember_free` test | VERIFIED |
| Zero-cost `opencode-go` chat models | 12 in both snapshots, identical ID sets (incl. `muse-ember-1.1-free`, `beam-free`, `cat-jam-free`) — note opencode-go is a subscription, "free" here means zero list price in metadata, not keyless access | counted this phase | VERIFIED (metadata) |
| OpenRouter / Kilo `:free` models | Snapshot models with `:free` IDs (17 on openrouter, 9 on kilo in the Rust snapshot) require the provider's own API key/account; free != keyless, and tool support is per-model snapshot capability | catalog metadata | VERIFIED (metadata) |
| Google AI Plan ("free" against plan quota) | Models carry no cost (`cost: []`); usage counts against the Google AI Ultra per-user quota endpoint. Not a free tier: eligibility, monthly allowance and burst limits are Google's, per account + OAuth client + endpoint | `catalog/google_ai_plan.rs` (5 models after Phase 6 fix) | INTENTIONALLY DIFFERENT (client config, §B) |
| Local providers (ollama, lmstudio, vllm, llama.cpp-style openai-compatible) | No account/key required by OpenCode; limits are the local host's | `catalog/local.rs` | VERIFIED |
| Keyless-host behaviour (`apiKey: false`) | An enabled provider without credentials gets `apiKey: false` only for upstream's keyless allowlist packages (or openai/azure), gated by derived auth kind so sigv4/access-token packages never go keyless | Rust resolver mirrors this (`key_disabled` in media entrypoints, resolver) | VERIFIED |

Quota honesty: no free-tier numeric quota (requests/day, tokens/month) is
asserted by either codebase in the snapshot — limits come from the provider at
request time (429/`Retry-After`, or plan-specific copy for Google AI Plan).
OpenCode Zen free-model availability is decided server-side by the `"public"`
key; identical client behaviour does not guarantee identical server-side
allowances, and this phase made no live free-tier requests to measure them.

## E. Credential & auth security posture (Rust)

- API keys: stored only as credential values in the SQLite credential store
  (0o600 DB file), selected via the `active` rules in `credentials/store.rs`;
  env-var connections are resolved at use time, never persisted.
- OAuth PKCE: S256 everywhere (`credentials/pkce.rs` — OpenAI 43-char verifier,
  GitLab/Poe 32-byte, Snowflake 48-byte, state/nonce 32-byte random); loopback
  redirect handling with state matching (`credentials/callback.rs`,
  `redirect.rs`), including Google's `ignoreStateMismatch` semantics.
- Token refresh: per-method `refresh` (ChatGPT/Codex, Copilot, xAI, GitLab,
  Poe-minted keys have none, Google AI Plan DPoP refresh); expired/invalid
  tokens surface the method's re-login message; a 401 with a stale access
  token forces one refresh-and-replay where upstream defines it.
- Logout/removal: `remove_connection` revokes first when supported (Google
  `/revoke` with 5s timeout; local removal proceeds on revoke failure), then
  deletes the row and activates the newest remaining credential.
- No real credentials were used or printed in Phase 6 testing: tests ran under
  an isolated `HOME`/`XDG_*` (`/tmp/opencode/phase6-home`), and a source grep
  for the upstream embedded Google client id/secret patterns and common key
  shapes found no embedded credentials in Rust (only test fixtures such as
  `"k"` / `Bearer sk-live` in bun-fetch tests).
