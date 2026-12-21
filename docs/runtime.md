# Runtime ownership

Start at [the binary](../src/main.rs) for process behavior and
[the supervisor](../src/server/runtime.rs) for service ordering.

## Dependency direction

`rustchan-cli` calls `chan`. The library never imports the binary. Parsing
precedes filesystem or logging side effects, so help and version queries
remain safe. The binary selects the console, registers path and port
overrides, prepares logging and the panic hook, builds Tokio, installs the
TLS provider, and dispatches either an admin action or the server.

The library owns each of the formerly duplicated modules once.

| Public paths under `chan` | Responsibility |
| --- | --- |
| `config`, `restart` | Effective settings, storage paths, instance identity and drain budgets |
| `db`, `models`, `pending_fs` | SQLite, domain data and durable filesystem operations |
| `error` | Shared `AppError`, conversions and application result type |
| `media`, `utils`, `captcha`, `updates` | Processing, shared helpers, challenges and release checks |
| `banner`, `favicon`, `templates`, `theme`, `theme_builder`, `cache` | Presentation, assets and cache policy |

`config::Config` and `CONFIG` resolve settings and environment overrides.
`config/paths.rs` owns the data root, layout migration, private permissions
and derived paths. Its public functions remain available under `chan::config`.
`error/http.rs` maps application errors to responses. Startup and task errors
carry diagnostic context through `anyhow::Result` to the CLI. HTTP handlers
use `AppError` and the existing request-aware error pages.

`server` exposes CLI types, admin dispatch, console configuration, cleanup
and server startup. The supervisor composes the HTTP router, private
middleware state, worker queue, console, TLS and Tor services. Handlers
and workers call the domain and storage modules. Keep binding, task
creation and signal handling out of domain code. Keep routes, admission
policy and board decisions out of the supervisor.

Tracing targets are part of the operator interface. Moved services retain
their historical CLI labels, including `rustchan_cli::server::server`.
For modules once compiled in both crates, `logging::core_event!` selects
the CLI prefix after log initialization and preserves `chan::` for direct
library callers. Explicit targets such as `server` remain unchanged.

## Startup and shutdown

1. Validate configuration and timer ranges. Open the database, reconcile
   interrupted restores and media work, load site defaults, probe media
   capabilities, then recover interrupted jobs and retention work.
2. Start workers and periodic jobs. Bind the selected plaintext socket.
   Required HTTPS disables public plaintext. With Tor enabled it keeps the
   protected loopback backend. Install signal handling before prompting
   for a first administrator. Headless installations retain browser setup.
3. Start console sampling and the interactive display when selected. Start
   Tor in the background, then console dispatch. Pre-bind TLS and any
   redirect socket before serving plaintext. HTTP owns route assembly,
   headers, middleware order, request limits and redirect policy. Each
   listener owns its cancellation wait. The ACME listener drives renewal
   only after binding and drops it when the listener exits.
4. A successful database probe opens ordinary request admission through
   `server::status::ServiceStatus`. The readiness endpoint can run during
   startup and checks database health and cancellation independently.
   An onion address is separate from local readiness and does not prove
   external reachability.
5. A signal, console shutdown or listener exit ends supervision. Cancel
   the shared token and drain listeners first (10 seconds plus a 2-second
   allowance). Workers, Tor, background tasks, admitted console operations
   and the final WAL checkpoint share a 60-second deadline. Check task
   results and wait for outstanding data access leases, including writes
   from cancelled requests. Failed drains skip the checkpoint. A busy or
   timed-out checkpoint reports an error and leaves SQLite WAL recovery
   available. The binary bounds Tokio shutdown at 10 seconds and flushes logs.

## Tor task ownership

When Tor is enabled, `detect::tor` owns one Arti client and onion service per
attempt. The supervisor keeps the stream limit and proxy tasks across attempts.
Active streams retain their individual loopback identities until they close.
Cancellation interrupts the initial delay and asynchronous bootstrap and
retry waits. A synchronous cache read can still finish. RustChan checks for
cancellation before launching and advertising the service. Shutdown stops
new streams and clears the advertised address. After HTTP drains, the server
closes and joins remaining proxies within the shared shutdown deadline.

The client uses `runtime/tor/cache` for directory data and `runtime/tor/state`
for persistent state. The `keystore` inside that state directory holds the
onion identity. Local HTTP readiness, an available address, Arti publication
status and a successful request from another client are separate observations.

## Applying the boundaries

For RustPost, follow the same direction using its own service types and
data paths. Keep configuration, status and errors local to each application.
Share a design only where the lifetimes and failure semantics agree.
