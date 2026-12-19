# OpenCode Rust v2.6.3 — Provider Acceptance (Phase 6)

Environment: Fedora, `/home/fefora/oc-port` (Rust 2.6.3); upstream reference
`/home/fefora/oc-ref-263` at `v2.6.3` (`af61279cc079a90a911258eea4d20790a4ad2ac7`,
verified with `git rev-parse HEAD` / `git describe --tags`). The Fedora copy had
no `.git`; a local baseline commit `f28eef7` ("Baseline before Phase 6 provider
parity work") was created so Phase 6 changes could be committed locally.
Nothing was pushed, tagged, published, or rewritten.

All test runs used an isolated home/config/data root
`HOME=/tmp/opencode/phase6-home XDG_CONFIG_HOME=/tmp/opencode/phase6-xdg XDG_DATA_HOME=/tmp/opencode/phase6-xdg`.
No real credentials existed there; no paid requests were made and no real
free-tier requests were made (no provider credentials were available to this
phase — live free-tier behaviour is therefore **NOT TESTED** live, only
verified at catalog/dispatch level). No accounts were created.

## Confirmed defects fixed (with regression tests)

1. **Google AI Plan model list missing `gemini-4-carbon`.**
   Upstream `plugin/provider/google-ai-plan.ts` lists five models in order
   (hydrogen, neon, carbon, 3.5-flash-lite, flash-lite-latest); Rust
   `crates/oc-ai/src/catalog/google_ai_plan.rs` had four.
   Fix: added `("gemini-4-carbon", "Gemini 4 Carbon")` in upstream position.
   Regression: `transform_clones_google_models_with_plan_fields` (extended).

2. **`deepinfra/images` entrypoint missing.**
   Upstream generated package `@opencode/ai/providers/deepinfra/images`
   (OpenAI Images variant with multipart field `image`, not `image[]`;
   base URL gains `/openai`) had no Rust dispatch and was absent from
   `CATALOG_PACKAGES`, so the snapshot's DeepInfra image-edit model
   (`PrunaAI/p-image-Edit`) was not loadable.
   Fix: `image_field` support in `crates/oc-ai/src/image/openai.rs`
   (incl. upstream's ">1 image with single field" unsupported error),
   `deepinfra` handler in `crates/oc-ai/src/providers/media/image.rs`,
   catalog-package registration.
   Regression: `deepinfra_images_and_openai_decisions_dispatch`,
   `bundled_snapshot_has_respan_and_gpt_6_3_astra` (deepinfra assertion).

3. **`openai/decisions` entrypoint missing.**
   Upstream `@opencode/ai/providers/openai/decisions` (snapshot model
   `openai/gpt-6-luna` decisions API) had no Rust dispatch/catalog entry.
   Fix: `openai_decision` in `crates/oc-ai/src/providers/media/decision.rs`
   mirroring upstream `openai()` settings handling (organization/project
   headers, `queryParams`), catalog-package registration.
   Regression: same two tests as (2).

4. **Bundled models.dev snapshot missing upstream v2.6.3 entries.**
   Rust snapshot had 335 providers vs upstream 336 (`respan` absent, 24 chat
   models) and lacked the `gpt-6.3-astra` chat model under `opencode`,
   `openai`, `openai-chatgpt`, `openai-codex` (all present upstream).
   Fix: inserted the upstream `respan` provider object
   (`RESPAN_API_KEY`, `openai-compatible` @ `https://gateway.respan.ai/v1`)
   and the four `gpt-6.3-astra` model objects into
   `assets/models-dev/snapshot.txt`. Provider sets now match upstream exactly
   (336 = 336, empty symmetric difference). Note `openai-chatgpt`/`openai-codex`
   are subscription-only: normalization folds them into the `openai` snapshot's
   subscription lists, which the regression test asserts.
   Regression: `bundled_snapshot_has_respan_and_gpt_6_3_astra`.

## Verification results (exact)

Focused Phase 6 tests (isolated HOME/XDG as above):

```
cargo test -p oc-ai --lib -- deepinfra_images_and_openai_decisions_dispatch \
  bundled_snapshot_has_respan_and_gpt_6_3_astra \
  transform_clones_google_models_with_plan_fields quota_mapping \
  transient_retry generated_key_signs
→ initially 5 passed, 1 failed (test asserted model.package on a
  uniform-package provider; fixed the test to use the effective package,
  then the subscription-list semantics for openai-chatgpt/codex)
→ final: bundled_snapshot subset 3 passed
  (bundled_snapshot_has_respan_and_gpt_6_3_astra,
   bundled_snapshot_has_muse_ember_free,
   streaming_normalize_matches_dom_on_bundled_snapshot)
```

Full provider crate:

```
cargo test -p oc-ai --lib
→ 186 passed; 0 failed; 0 ignored   (184 pre-existing + 2 new Phase 6 tests)
```

Formatting, compilation, strict Clippy:

```
cargo fmt --all -- --check                              → clean
cargo clippy -p oc-ai --all-targets --no-deps -- -D warnings → clean (0 warnings)
cargo check --workspace                                 → Finished dev profile, clean
node scripts/differential/run.mjs --selftest            → "differential selftest passed"
```

The full 249-case live differential suite was **not** re-run this phase
(it requires building/running both binaries against each other; the previous
phase recorded 249/249, see `UPSTREAM_V263_REFERENCE.md`). The selftest and the
static comparative inventory below are this phase's differential evidence.

## Comparative inventory evidence (upstream v2.6.3 vs Rust, computed this phase)

- Native packages: upstream `providers.ts` exports 38 providers / 139 package
  exports; `provider-packages.generated.ts` lists 131 generated entrypoints
  (auth: api-key 111, access-token 13, sigv4 5, auth-token 2). After fixes,
  128/131 generated entrypoints are in Rust `CATALOG_PACKAGES` with dispatch;
  the 3 absent are `google/interactions-images`,
  `google-vertex/interactions-images`, and the `opencode` root entrypoint.
- Core plugins: every upstream `plugin/provider/*.ts` integration has a Rust
  counterpart (catalog plugin, credential flow, or configured-provider
  handling); §B of the matrix classifies each. The only intentional
  divergence is Google AI Plan OAuth client configuration (operator-supplied
  `OPENCODE_GOOGLE_OAUTH_CLIENT_ID`[/`..._SECRET`] instead of upstream's
  embedded allowlisted Desktop client; Rust source contains neither the
  upstream client id nor secret — grep clean).
- Catalog snapshot: providers 336 = 336. Model-type counts — upstream:
  chat 9,735 / image 395 / video 251 / embedding 247 / speech 175 /
  decision 151 / transcription 146 / realtime 39 (11,139 total); Rust after
  fixes: chat 9,739 / image 396 / video 251 / embedding 247 / speech 0 /
  decision 152 / transcription 148 / realtime 39 (10,972 total).
  Chat-model delta: 21 upstream-only, 25 Rust-only (independent snapshot
  refresh times; both lists in the repo history of this phase's analysis —
  largest upstream-only group is `llmgateway`/`llmgateway-providers`).

## Free-model compatibility (verified, metadata level)

- `opencode` zero-cost chat models: 59 in both snapshots, identical ID sets,
  all tool-capable; `opencode-go`: 12 in both, identical sets.
- Keyless Zen behaviour and `OPENCODE_DISABLE_FREE_MODELS` match upstream
  (`catalog/plugins.rs`); `PREFERRED_FREE` order
  (`big-pickle`, `deepseek-v4.1-flash-free`, `muse-spark-1.3-contributor-free`)
  is byte-identical to upstream `model.ts`.
- No numeric free-tier quota is claimed by either codebase; server-side
  allowances for the `"public"` key were not measured (no live requests).

## Authentication / credential security checks performed

- OAuth PKCE (S256, per-flow verifier lengths), loopback callback, DPoP
  signing for Google AI Plan (test `generated_key_signs_a_verifiable_proof`),
  token refresh incl. DPoP nonce/server-time retries, 401 forced-refresh
  hooks, expired-token re-login messages (Poe expiry, Google `invalid_grant`),
  logout = revoke-then-delete (`remove_connection`), SQLite credential store
  selection semantics and `0o600` DB permissions — all covered by existing
  `oc-ai` tests (186 passing, above) under isolated HOME/XDG.
- Secret scan: grep of `crates/` + `assets/` for the upstream Google client
  id/secret strings and common API-key shapes found **no embedded
  credentials** (only inert test fixtures). No credential values appear in
  this phase's code, tests, logs, or docs.

## Remaining differences (accepted, documented in the matrix)

1. **MISSING protocols**: AssemblyAI transcription, Cartesia speech,
   ElevenLabs speech/transcription — upstream media-only providers with no
   Rust protocol (`SpeechProtocol`/`TranscriptionProtocol` enums lack them).
2. **PARTIAL**: Google/Vertex `interactions-images` protocol absent (image
   models route via generateContent `google/images` instead); standalone
   `@opencode/ai/providers/opencode` root package does not resolve (bundled
   opencode models work via their per-API packages).
3. **PARTIAL**: bundled snapshot contains no speech-type models (175 upstream)
   — speech discovery relies on realtime voices / explicit configuration.
   Speech transport for openai/openai-compatible/opencode/xai/google exists.
4. **PARTIAL / NOT TESTED live**: claude-agent, modal, sap-ai-core configured
   paths were not exercised live this phase; no live provider requests of any
   kind were made (no credentials provisioned, by design).
5. **INTENTIONALLY DIFFERENT**: Google AI Plan requires operator-supplied
   OAuth client configuration (no embedded third-party credential). A user
   with only upstream's one-click sign-in expectation must configure their
   own authorized Google OAuth client (`OPENCODE_GOOGLE_OAUTH_CLIENT_ID`,
   optionally `OPENCODE_GOOGLE_OAUTH_CLIENT_SECRET`).
6. Snapshot chat-model drift (21 upstream-only / 25 Rust-only) persists until
   the next mutual snapshot refresh; provider-level parity (336) holds.

## Acceptance criteria

- [x] Every upstream provider classified (`V263_PROVIDER_PARITY_MATRIX.md`: 38 native + 27 core-plugin rows + catalog class + free-model class).
- [x] Critical auth paths work (OAuth flows/PKCE/DPoP/refresh/revoke exercised by unit tests under isolated HOME/XDG; no live OAuth performed).
- [x] Free-model behaviour accurately documented (identical zero-cost ID sets, keyless Zen semantics, no invented quotas).
- [x] No credentials leak into source, logs, or artifacts (grep-clean; isolated test roots).
- [x] No provider quota bypass implemented (Google quota mapping mirrors upstream copy/retry only).
- [x] Regression tests pass (186/186 `oc-ai`, fmt + strict Clippy + workspace check clean, differential selftest passed).
- [x] Changes committed locally (see git log; not pushed).
