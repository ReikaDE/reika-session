# SPDX-FileCopyrightText: 2026 ReikaDE contributors
# SPDX-License-Identifier: GPL-3.0-or-later

prefix := env("PREFIX", "/usr/local")
destdir := env("DESTDIR", "")
profile := "release"

default:
    @just --list

build:
    cargo build --profile {{profile}} --locked

test:
    cargo test --locked

# With a private systemd, in a sandbox. Not in CI, which has no systemd.
sandbox *cases:
    tests/sandbox/run.sh {{cases}}

run *args:
    cargo run -- {{args}}

lint:
    cargo fmt --all -- --check
    cargo clippy --locked --all-targets -- -D warnings

install: build
    install -Dm755 target/{{profile}}/reika-session "{{destdir}}{{prefix}}/bin/reika-session"
