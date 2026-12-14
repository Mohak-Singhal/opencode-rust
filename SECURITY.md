# Security notes

## Server exposure

The server library permits unauthenticated binding only to literal loopback IP addresses (IPv4 `127.0.0.0/8` or IPv6 `::1`). Non-loopback bindings require a non-empty password. Hostnames such as `localhost` are not accepted for unauthenticated binding because their resolution is environment-dependent.

Do not expose a server to untrusted networks without authentication and an appropriate network boundary.

## Filesystem boundaries

- `fs.read` resolves and checks the requested file against the selected location, opens the file before returning from the backend, and streams from that opened handle.
- `fs.list` and `experimental.fs.write` retain their compatibility behavior. In particular, `fs.list` can accept absolute paths and `experimental.fs.write` is not confined to the selected location.
- The selected location must therefore not be treated as a complete filesystem sandbox.

## Browser tunnel egress

The browser tunnel validates resolved addresses before connecting and connects to those checked socket addresses directly. Loopback targets are restricted to localhost or explicit grants. Private-network access requires the configured policy or an explicit grant. The classifier explicitly denies metadata, reserved, documentation, benchmarking and selected non-global special-purpose ranges. Protected management ports cannot be granted.

Private LAN access can be enabled with `OPENCODE_BROWSER_ALLOW_PRIVATE_LAN=1`; this is a broad trust decision and should be used only in a controlled environment.

## Request body limits

Ordinary JSON operations are limited to 64 MiB. Binary uploads and file-rich operations retain a 512 MiB maximum. A shared 512 MiB reservation budget bounds aggregate buffered request bodies; saturated requests receive `503 Service Unavailable`, and oversized bodies receive `413 Payload Too Large`.

These limits are transport safeguards, not a substitute for authentication, per-user quotas or upstream request throttling.

## Process environment

For `serve --stdio`, server passwords are captured and removed before the runtime starts; other server modes retain their existing environment behavior. Persistent-PTY handoff data is captured and removed before a `serve` runtime starts. ACP client identity and Claude SDK version are supplied to child processes through child-specific environment settings rather than mutating the parent environment from asynchronous tasks.

## Verification status

The repository's Windows workflow is currently manual and Windows runtime behavior is not yet release-verified. Security-sensitive changes require compilation, unit/integration tests and platform validation before release approval.
