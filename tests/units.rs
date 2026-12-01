// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The units, checked with `systemd-analyze verify`, which also finds
//! cycles. It starts nothing. Skipped where it is not installed.

use std::{fs, path::Path, process::Command};

#[test]
fn the_units_are_valid_and_have_no_cycle() {
    let installed = Command::new("systemd-analyze").arg("--version").output();
    if !installed.is_ok_and(|o| o.status.success()) {
        eprintln!("skipped: no systemd-analyze");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let units = Path::new(env!("CARGO_MANIFEST_DIR")).join("data/units");
    let mut paths = Vec::new();
    for unit in fs::read_dir(units).unwrap() {
        let unit = unit.unwrap();
        // The programs may not be installed here.
        let text = fs::read_to_string(unit.path()).unwrap();
        let lines = text.lines().map(|line| match line.strip_prefix("ExecStart=") {
            Some(command) => {
                assert!(command.starts_with('/'), "{command}");
                "ExecStart=/bin/sh -c true"
            }
            None => line,
        });
        let path = dir.path().join(unit.file_name());
        fs::write(&path, lines.collect::<Vec<_>>().join("\n") + "\n").unwrap();
        paths.push(path);
    }
    assert!(paths.len() >= 6);
    let output = Command::new("systemd-analyze")
        .args(["--user", "--man=no", "--generators=no", "verify"])
        .args(&paths)
        .env(
            "SYSTEMD_UNIT_PATH",
            format!("{}:/usr/lib/systemd/user", dir.path().display()),
        )
        .env("XDG_RUNTIME_DIR", dir.path())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stderr);
    // Also problems that it does not fail for. Other packages' units may
    // have some, so only those about these units count.
    let ours = |line: &&str| line.contains("reika-") || line.contains("cycle");
    let problems: Vec<&str> = text.lines().filter(ours).collect();
    assert!(problems.is_empty(), "{text}");
    assert!(output.status.success(), "{text}");
}

/// `immutable` (`[$i]`) could lock the user's settings in Plasma.
#[test]
fn kded6_settings_have_reasons_and_lock_nothing() {
    let text = include_str!("../data/xdg/kded5rc");
    let lines: Vec<&str> = text.lines().filter(|l| !l.starts_with("# SPDX")).collect();
    let mut modules = 0;
    for (i, line) in lines.iter().enumerate() {
        assert!(line.starts_with('#') || !line.contains('$'), "{line}");
        if line.starts_with('[') {
            modules += 1;
            assert!(line.starts_with("[Module-") && line.ends_with(']'), "{line}");
            assert!(i > 0 && lines[i - 1].starts_with("# "), "no reason: {line}");
            assert_eq!(lines[i + 1], "autoload=false", "{line}");
        } else {
            assert!(
                line.is_empty() || line.starts_with('#') || *line == "autoload=false",
                "{line}"
            );
        }
    }
    assert_eq!(modules, 10);
}
