# Rustls ACME date and time compatibility patch

The patched runtime comes from the crates.io rustls-acme 0.15.4 package
at upstream commit `b74626e54e16019a3056a7421caf1ebb68553b2f` with archive
SHA-256 `64f24daec4ed0dfe6327bcb2b8045bf1d1cb4835e4f824d4cf487140f4b0cee4`.

The manifest replaces Chrono with Time. Certificate validity timestamps
come directly from the existing X.509 parser. The renewal calculation
still waits until one-third of the validity period remains and schedules
immediate renewal when that time has passed.

RustChan uses the low-level acceptor, resolver and directory cache. This
copy omits upstream demo servers, their development dependencies, stream
and framework adapters, and unused cache and configuration helpers.
It still decodes all offered challenges and answers only TLS-ALPN-01.
RustChan enables `tokio-util/compat` directly for its listener. Certificate
renewal and the listener's TLS parameters are unchanged.

Remove the patch when a compatible upstream release no longer needs Chrono.
