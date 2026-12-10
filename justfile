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
    @just destdir="{{destdir}}" prefix="{{prefix}}" install-data

# The units and settings have the paths of a package, under /usr.
install-data:
    install -Dm644 data/reika.desktop "{{destdir}}{{prefix}}/share/wayland-sessions/reika.desktop"
    install -Dm644 -t "{{destdir}}{{prefix}}/lib/systemd/user" data/units/*
    install -Dm644 -t "{{destdir}}{{prefix}}/lib/systemd/user/mako.service.d" data/mako/*
    install -Dm644 -t "{{destdir}}{{prefix}}/share/xdg-desktop-portal" data/portals/*
    install -Dm644 -t "{{destdir}}{{prefix}}/share/reika/xdg-dark/gtk-3.0" data/xdg-dark/gtk-3.0/*
    install -Dm644 -t "{{destdir}}{{prefix}}/share/reika/keyring" data/keyring/*
    install -Dm644 -t "{{destdir}}{{prefix}}/share/reika/xdg" data/xdg/*
    install -Dm644 data/dconf/profile "{{destdir}}{{prefix}}/share/reika/dconf/profile"
    install -Dm644 -t "{{destdir}}{{prefix}}/share/reika/comp" data/comp/*
    install -Dm644 -t "{{destdir}}{{prefix}}/share/reika/idle" data/idle/*
    install -Dm644 -t "{{destdir}}{{prefix}}/share/reika/waybar" data/waybar/*
