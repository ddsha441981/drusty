# drusty — developer task runner. Run `just` to list recipes.

# List available recipes
default:
    @just --list

# Build the workspace
build:
    cargo build --workspace

# Format all Rust code
fmt:
    cargo fmt --all

# Format check (CI gate G1)
fmt-check:
    cargo fmt --all --check

# Lint with clippy, warnings are errors (CI gate G2)
lint:
    cargo clippy --workspace --all-targets -- -D warnings

# Run all tests (CI gate G3)
test:
    cargo test --workspace

# Verify commit messages follow Conventional Commits
commit-lint:
    cog check

# Regenerate CHANGELOG.md from conventional commits
changelog:
    cog changelog > CHANGELOG.md

# Preview changelog without writing the file
changelog-preview:
    cog changelog

# All local gates before pushing
check: fmt-check lint test commit-lint
