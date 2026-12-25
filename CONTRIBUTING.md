# Contribute to RustChan

You can help by reporting a bug, improving the docs, or making a focused code
change. You do not need to build RustChan to suggest a documentation correction.
Start by checking existing [issues](https://github.com/csd113/RustChan/issues)
and pull requests for related work.

[All guides](README.md#documentation) · [Support](SUPPORT.md) · [Code of Conduct](CODE_OF_CONDUCT.md)

For a security defect, read [SECURITY.md](SECURITY.md) before posting details.
Keep credentials, private media, personal information, and real instance data out
of reports, commits, screenshots, and fixtures. Discuss the problem and scope
before starting a large behavior or architecture change.

## Build and run

Install Git, [Rust through rustup](https://rustup.rs), and your platform's native
build tools. The checkout, CI, and native release builds use **Rust 1.101.0**.
The supported minimum is also **1.101.0**, which the Docker builder installs and selects.
Linux needs a C/C++ build toolchain; macOS needs Xcode Command Line Tools; Windows
MSVC builds need the Visual Studio C++ build tools and Windows SDK.

```sh
git clone https://github.com/csd113/RustChan.git
cd RustChan
cargo build --locked --release
```

On macOS/Linux, start a local trial with:

```sh
CHAN_HOST=127.0.0.1 CHAN_TOR_SUPPORT=false ./target/release/rustchan-cli
```

On Windows, use PowerShell:

```powershell
$env:CHAN_HOST = "127.0.0.1"
$env:CHAN_TOR_SUPPORT = "false"
.\target\release\rustchan-cli.exe
```

Follow [first setup](SETUP.md#finish-setup). Data defaults to
`target/release/rustchan-data`; use an absolute `--data-dir` if you want to keep it
outside build output. Do not use production data for development checks.
FFmpeg is [optional for media processing](SETUP.md#install-ffmpeg).

Default features include `tls-self-signed`. Other supported build modes are
`--no-default-features`, optional `--features tls-acme`, and `--all-features`.
Keep `rust-version` and `cargo-msrv` metadata aligned. Do not change the toolchain,
features, lockfile, or dependencies as unrelated cleanup; consider existing
crates and the standard library before adding a dependency.

## Make a focused change

Start from the current default branch, or the working branch agreed for your task:

```sh
git switch main
git pull --ff-only
git switch -c docs/short-description
```

Use a descriptive name such as `fix/`, `feature/`, or `docs/`. Keep unrelated work
intact. Preserve routes, element IDs, form fields, JavaScript/CSS hooks,
no-JavaScript fallbacks, and public APIs unless the change needs to update them.

A pull request should explain the problem and resulting behavior, list affected
areas and validation results, and identify migrations, compatibility concerns,
operator steps, or remaining risks. Link the issue when one exists. Do not put
uncoordinated vulnerability details in a public PR.

## Validation

For application changes, run the baseline checks:

```sh
cargo fmt --all --check
cargo check --locked --workspace --all-targets --all-features
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
cargo clippy --locked --workspace --all-targets --no-default-features -- -D warnings
cargo build --locked --workspace --all-features
cargo test --locked --workspace --all-features --no-fail-fast
RUSTDOCFLAGS="-D warnings" cargo doc --locked --workspace --all-features --no-deps
```

The last line uses POSIX-shell environment syntax. In PowerShell set
`$env:RUSTDOCFLAGS = "-D warnings"` before the `cargo doc` command.

[rustfmt.toml](rustfmt.toml) pins the 2024 style for the normal format check.
Clippy checks the default self-signed build, the ACME build and the manual-only
TLS fallback. CI also lints the macOS and Windows paths with all features.

The focused regressions use small synthetic inputs for CSRF/uploads, update
checks, retained recovery, log counting, console behavior, and backup safety.
For startup or request changes, add an appropriate disposable local smoke check.
Keep generated evidence out of commits.

Documentation-only changes can use documentation, YAML, and link checks instead
of compiling. There is no separate Markdown site build in this repository.
Check relative paths and heading links, keep README artwork references working,
validate examples against code, and always run:

```sh
git diff --check
python3 tools/check_local_tooling.py
```

### Binary-upgrade validation

The [release workflow](.github/workflows/release.yml) sends all five native
archives to the [upgrade workflow](.github/workflows/upgrade.yml) before draft
creation. To check a branch without publishing, dispatch **Binary upgrade** on
that branch. It builds the candidate from source. Ordinary push CI runs the
Rust regressions separately.

[`binary_upgrade.py`](tools/upgrade/binary_upgrade.py) replaces only the executable
in a disposable 1.8.1 installation. It checks retained rows, files, sessions and
media through restart, then restores the complete stopped copy with its original
binary and checks it again. Media must return HTTP 200 and the original bytes
on every platform. When advancing the baseline, update `BASELINE_VERSION` and
all five archive hashes together from the published release's `SHA256SUMS.txt`.
Keep the [older updater recovery rules](docs/software-updates.md#retiring-an-older-updater)
and their Rust admission and migration checks intact.

## Code and data changes

See [runtime ownership](docs/runtime.md) for the CLI, library and server boundaries.

The workspace lint tables in [Cargo.toml](Cargo.toml) deny warnings and forbid
unsafe Rust. The named pedantic and nursery lints preserve the pinned compiler's
coverage. Review additions individually when the toolchain changes.
[clippy.toml](clippy.toml) identifies database and map guards that must be
released before an await. New workspace packages inherit the lint policy with
`[lints] workspace = true`. Use a narrow `#[expect(..., reason = "...")]` for a
verified exception. Unfulfilled expectations fail the build.
Both patched crates in `vendor/` are outside the workspace and retain
their upstream lint configuration. Review dependency exceptions in [deny.toml](deny.toml).

Treat posts, uploads, archives, paths, cookies, headers, configuration, environment
variables, and databases as untrusted. Validate them before changing files,
writing data, redirecting, restoring, or launching a process. Authentication,
moderation, backup, restore, and migration work should stop safely when state is
uncertain and avoid partial-success outcomes.

Released schema changes need a forward migration tied to a release. Preserve data
and reject unknown, partial, or corrupt schemas. Validate relevant fresh, upgrade,
invalid-input, rollback, and backup/restore paths under the test policy below.
See the [database guide](docs/sqlite-engineering.md).

### Tests and fixtures

Add a new test only when needed for an important concrete behavior or confirmed
regression. Explain the failure it catches, why existing validation is insufficient,
and its maintenance and execution cost first. Prefer the smallest focused test;
avoid speculative coverage, duplicate assertions, implementation-detail tests,
and expensive full-app tests by default. New tests belong in a clearly named
`tests` directory under their owning subsystem, with correct discovery wiring.
Do not run removed suites or recreate them solely to replace deleted coverage.

Fixtures must be small, synthetic or safe to redistribute, and free of private
instance data or identifying metadata.

## Documentation and generated files

When behavior changes, update its authoritative guide and add a concise changelog
entry. Keep new work under **Unreleased** until it ships; move it into the named
release section when preparing that release. Preserve published release history.
Each permanent document needs a continuing purpose. Prefer linking to one guide
over repeating the same instructions across files.

Keep completed audits, AI activity reports, implementation plans, debugging
transcripts, benchmarks, and temporary validation output out of Git. Put useful
verified conclusions in the relevant guide. Use Git history for past investigations;
do not create obsolete report archives. Preserve operational, security, licensing,
compliance, and release records.

Use ignored `output/` or `audit-output/`, or a location outside the checkout, for
disposable evidence. Keep test infrastructure separate from its output.
`tools/check_local_tooling.py` verifies that designated local instructions and
generated evidence remain untracked.

Do not hand-edit generated output when a source or generator is authoritative.
Commit generated files only when intentionally versioned and required; explain
how they were regenerated. Never commit runtime data, databases, backups, logs,
credentials, TLS/Tor keys, private media, or large temporary artifacts. Do not
promise anonymity, perfect security, availability, or legal compliance.

## License

Contributions are provided under RustChan's [MIT license](LICENSE). Preserve
third-party licenses and the provenance of the [AAC](vendor/symphonia-codec-aac/RUSTCHAN-PATCH.md)
and [ACME](vendor/rustls-acme/RUSTCHAN-PATCH.md) patches.
