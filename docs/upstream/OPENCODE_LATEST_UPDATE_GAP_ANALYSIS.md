# OpenCode Upstream Update Gap Analysis (`v2.6.3 → v2.6.6`)

**Date:** `2026-12-22`
**Pinned Rust Parity Baseline:** `anomalyco/opencode` tag `v2.6.3` (`af61279cc079a90a911258eea4d20790a4ad2ac7`)
**Latest Stable Upstream Release:** **`v2.6.6`** (`2026-12-20T07:28:46Z`)
**Intermediate Stable Releases:** `v2.6.4` (`2026-12-18T11:30:33Z`), `v2.6.5` (`2026-12-19T21:22:27Z`)
**Notable Pre-Release:** `opencode-native 0.1.0-preview.7` (`cli-rs-v0.1.0-preview.7`, `2026-12-21T22:27:34Z`) — out of scope for stable parity.
**Status:** Audit only — **no implementation changes applied** to the pinned `v2.6.3` baseline.

## 1. CLI / Core / API / Auth / TUI Gap Matrix (`v2.6.3 → v2.6.6`)

| Upstream PR / Release | Area | Change Summary | Classification |
| --- | --- | --- | --- |
| `#65524`, `#72657` (`v2.6.4`) | Tools / Shell / Code Mode | Middle-truncation (head + tail preserved) with consistent omitted-range marker & saved output path | New feature missing |
| `#71719` (`v2.6.4`) | Code Mode | Guide persistent REPL sessions to keep intermediates in variables | Behavioral difference |
| `#72433` (`v2.6.4`) | Shell | Non-interactive env defaults (`TERM=dumb`, `NO_COLOR=1`, `COLORTERM=""`, `GIT_TERMINAL_PROMPT=0`, `GIT_EDITOR=false`, `DEBIAN_FRONTEND=noninteractive`, quiet Cargo/pip) for pipe-backed shells | Behavioral difference |
| `#72688` (`v2.6.4`) | Transcription API | Extend `POST /api/experimental/generate/transcription` for audio-capable chat models, `model.variant`, optional `images`, upfront validation, no retry on content-filter | New feature missing |
| `#72716` (`v2.6.4`) | HTTP Server | Raise keep-alive timeout `5s → 60s` (`65s` header timeout) | Performance-related |
| `#72717` (`v2.6.4`) | SSE / Event Stream | Per-frame flushed `gzip` compression for `/api/event` when requested by client | Performance-related |
| `#72725` (`v2.6.4`) | HTTP API | Weak `ETag` + conditional `304 Not Modified` on catalog `GET`/`HEAD` routes (up to 2 MiB), exposing `ETag` and `Vary` via CORS | Performance-related |
| `#72241` (`v2.6.4`) | Providers | Preserve Claude Code structured usage-window rate-limit details on `provider.quota` | Behavioral difference |
| `#72418` (`v2.6.4`) | Tools (`read`) | Include `path` and MIME type on `read` media results | Behavioral difference |
| `#70566` (`v2.6.4`) | Providers / Catalog | Refresh bundled `models.dev` catalogs (Anthropic, OpenAI, OpenCode) | New feature missing |
| `#72762` (`v2.6.4`) | Providers / Images | Support GitHub Copilot image generation/editing models under `generate_image` | New feature missing |
| `#72432` (`v2.6.4`) | Providers | Prevent Claude/OpenAI context-cap transforms & Azure `baseURL` expansion from recreating removed models as stubs | Bug fix (correctness) |
| `#71864` (`v2.6.4`) | Subagents | Recheck held child subagents when blocking pending inbox rows are cancelled | Bug fix (reliability) |
| `#71528` (`v2.6.4`) | CLI / Shell | Quiet-cancel persistent shells when `opencode run` exits | Bug fix (reliability) |
| `#72721`, `#72755` (`v2.6.4`) | Config / Watcher | Stop watching missing local dirs; await unsubscribe before re-watching replaced skill dirs | Performance / reliability |
| `#72318` (`v2.6.4`) | Service (Windows) | Report owning process when managed service port cannot bind | Windows-only |
| `#64886` (`v2.6.4`) | MCP OAuth | Accept Microsoft Entra multi-tenant `{tenantid}` issuer templates when origin/path match (reject other mismatches) | Security-sensitive auth fix |
| `#73058`, `#73079` (`v2.6.5`) | Providers / TUI | Default Google AI plan sessions & TUI sign-in to Gemini Helium (`high` effort) | Behavioral difference |
| `#73539` (`v2.6.5`) | Core Loop | Continue model execution after an empty stop response instead of ending prematurely | Bug fix (reliability) |
| `#73209` (`v2.6.5`) | Code Mode | Make `llm()` calls stateless (no temp session history, usage still recorded on parent) | Behavioral / perf |
| `#72486` (`v2.6.5`) | Streaming | Publish first streamed model delta immediately | Performance-related |
| `#73106` (`v2.6.5`) | Claude Agent | Accept bare tool names | Bug fix (compatibility) |
| `#72662` (`v2.6.5`) | MCP OAuth | Send configured MCP headers during same-origin OAuth requests | Bug fix (auth) |
| `#72908` (`v2.6.5`) | Permissions | Avoid activating idle locations merely to list pending permissions | Performance-related |
| `#71897` (`v2.6.5`) | TUI / Mini | Add cache telemetry to native TUI and Mini views | New feature missing |
| `#71471`, `#71459` (`v2.6.5`) | TUI | Open session timeline immediately while older prompts load; delayed loading overlay on `--continue` | Performance-related |
| `#71427` (`v2.6.5`) | TUI | Complete nested files correctly in configured prompt references | Bug fix |
| `#72910` (`v2.6.5`) | Sessions / Permissions | Skip empty permission and form writes while synchronizing session family | Performance-related |
| `#73679` (`v2.6.6`) | HTTP API / Plugins | Optional `include=files` and conditional `revision` on `GET /api/plugin/gui` (512 files / 2 MiB file / 16 MiB total limits) | New feature missing (primarily Web/remote GUI) |

## 2. Out-of-Scope Changes (`Desktop / Web Only`)

- Consolidated Sessions sidebar, **Hide** replacing **Archive**, Web browser support expansion (Safari/iOS 17.4+, Firefox 112+, Chrome/Edge 114+), Desktop unified model picker, expanded WGSL/shader GUI plugin SDK, Media panel infinite scroll, Rune GPU/Metal/DX12/Vulkan rendering & accessibility polish, Linux KDE Wallet cookie import, and Windows embedded browser improvements.

## 3. Recommended Upgrade Plan (Dependency Order — Future Phase)

1. **Wave 1 — Correctness, Security & Low-Risk Core Fixes (no schema breakage):**
   - `#64886` (Entra `{tenantid}` MCP OAuth issuer validation) & `#72662` (same-origin MCP OAuth headers)
   - `#72432` (prevent recreated stub models), `#73539` (continue after empty stop), `#71864` (held subagent recheck), `#71528` (quiet-cancel persistent shells on `run` exit), `#73106` (bare Claude tool names), `#72721`/`#72755` (watcher cleanup)
2. **Wave 2 — Performance & Protocol Efficiency:**
   - `#72716` (60s HTTP keep-alive), `#72725` (weak `ETag`/`304` on catalog routes), `#72717` (gzip `/api/event`), `#72486` (immediate first delta), `#72908`/`#72910` (skip idle location boot & empty writes), `#73209` (stateless Code Mode `llm()`)
3. **Wave 3 — Tool & TUI UX Enhancements:**
   - `#65524`/`#72657` (middle-truncation marker), `#72433` (non-interactive shell env defaults), `#72418` (`read` media path/MIME), `#71471`/`#71459` (progressive TUI timeline load), `#71897` (cache telemetry), `#71427` (nested prompt completions)
4. **Wave 4 — Catalog & Multimodal Extensions:**
   - `#70566` (`models.dev` refresh), `#73058`/`#73079` (Gemini Helium default), `#72688` (extended transcription endpoint), `#72241` (`provider.quota` details), `#72762` (Copilot image models)
5. **Wave 5 — Re-pin upstream checkout to `v2.6.6` and rerun the full 249+ case differential suite.**
