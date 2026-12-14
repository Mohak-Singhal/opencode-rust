# Architecture

## Runtime shape

The workspace is organized around a transport-independent core, a backend adapter, and a CLI composition root.

```text
CLI / composition root (opencode-rs)
        |
        v
HTTP transport (oc-server) ---> generated API contract (assets/openapi.json)
        |
        v
Backend adapter (oc-backend)
        |
        v
Application orchestration (oc-core)
        |
        +--> providers, tools, plugins, MCP, browser, sessions
        |
        v
Infrastructure crates: storage, schema, config, utilities, VCS, PTY
```

The diagram shows the principal request path, not every dependency edge. Some capabilities are used directly by the CLI or backend rather than through the HTTP request path.

## Crate responsibilities

| Crate | Responsibility |
|---|---|
| `opencode-rs` | CLI parsing and commands, runtime composition, ACP, service lifecycle, shutdown |
| `oc-server` | HTTP routing, authentication, request validation, response envelopes, WebSockets, generated API contract |
| `oc-backend` | Implements the server backend interface and adapts requests to application services |
| `oc-core` | Session and agent orchestration, provider coordination, tools, plugins, browser policy, application behavior |
| `oc-ai` | Provider/model integration and AI protocol support |
| `oc-tools` | Tool implementations and execution adapters |
| `oc-mcp` | Model Context Protocol client/server integration |
| `oc-codemode` | Code-mode interpreter and Bun worker integration |
| `oc-persistent-pty` | Persistent terminal lifecycle and restart handoff |
| `oc-storage` | Persistent state and storage primitives |
| `oc-config` | Configuration loading and merging |
| `oc-schema` | Shared schema and validation types |
| `oc-util` | Cross-cutting filesystem, logging, proxy, version and utility support |
| `oc-git` | Git/VCS operations and path helpers |
| `oc-tui` | Terminal user interface |
| `oc-tunnel` | Remote tunnel client |
| `oc-plugin` | Plugin runtime and host-facing support |

## API request flow

1. Axum routes a request to the operation entry point in `oc-server`.
2. Authentication and request-context setup run before operation handling.
3. The router decodes bounded request bytes, path parameters and query parameters.
4. Generated dispatch maps the operation to the `Backend` trait.
5. `oc-backend` resolves the location/session context and delegates to `oc-core` services.
6. The transport encodes the compatibility response envelope or streams the response.

`assets/openapi.json` is authoritative for public HTTP operation shapes. `crates/oc-server/codegen/gen.py` generates the Rust operation table, request/response types, backend trait and generic dispatcher. Hand-written transport types and special handlers live alongside the generated layer.

One known layering exception remains: the `oc-server::Spaces` interface currently exposes `Arc<oc_core::space::SpaceStore>`, giving the transport crate a direct core dependency. Moving that contract into a neutral interface crate is a future boundary-cleanup task.

## Architectural constraints

- Keep HTTP-specific decoding and response framing in `oc-server`; do not make application services depend on Axum request types.
- Keep endpoint-to-service adaptation in `oc-backend`; keep application behavior in `oc-core` and domain crates.
- Treat generated files as derived artifacts. Update the OpenAPI source and generator, regenerate, and run `gen.py --check`.
- Keep process environment changes at the single-threaded startup boundary. Runtime tasks should receive explicit configuration and child-specific environment.
- Keep filesystem confinement decisions coupled to the file handle used for reads.
- Keep network egress checks attached to the resolved socket addresses actually used for connection.
