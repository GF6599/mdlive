set shell := ["bash", "-uc"]

# Show available recipes
default:
    @just --list

# Preview a Markdown file
[group('run')]
[positional-arguments]
run *args:
    cargo run -- "$@"

# Record doc/demo.gif from demo.tape
[group('run')]
demo:
    cargo build --locked --release
    mkdir -p doc
    vhs demo.tape

# Lint with warnings denied
[group('dev')]
lint:
    cargo clippy --locked --all-targets -- -D warnings

# Format the workspace in place
[group('dev')]
fmt:
    cargo fmt --all

# Run the full test suite
[group('dev')]
test:
    node --test tests/live.test.mjs
    cargo test --locked --all-targets

# Pinned, so a newer cargo-deny cannot change the verdict on one machine.
cargo_deny := "0.20.2"

# Install the tools the gate needs beyond the Rust toolchain
[group('dev')]
tools:
    cargo install --locked cargo-deny@{{ cargo_deny }}

# Check advisories, licences, duplicate crates and sources against deny.toml
[group('dev')]
deny:
    cargo deny --locked check

# `fmt` rewrites files, so the gate checks the format with its own command.

# Run the whole quality gate
[group('dev')]
check: lint test deny
    cargo fmt --all -- --check

# Build the release binary, sign it ad hoc, and copy it to dist/
[group('deploy')]
build:
    cargo build --locked --release
    mkdir -p dist
    cp target/release/mdlive dist/
    codesign --force --sign - dist/mdlive

# Install the dist binary to ~/self-made-bin/ as a new file, because macOS kills a binary rewritten in place
[group('deploy')]
ship: build
    cp dist/mdlive ~/self-made-bin/mdlive.new
    mv -f ~/self-made-bin/mdlive.new ~/self-made-bin/mdlive
