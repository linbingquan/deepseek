// Build-time metadata for `deepseek -V` / `--version`.
//
// Every value has a fallback so the build never fails outside a git checkout
// (e.g. crates.io source tarballs, or when `git` is not installed).

use std::process::Command;

fn output(cmd: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(cmd).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?;
    let s = s.trim();
    if s.is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}

fn main() {
    // Short commit hash + commit date. The DATE is the commit date, not the
    // build time, so identical commits produce identical output (reproducible).
    let hash = output("git", &["rev-parse", "--short", "HEAD"])
        .unwrap_or_else(|| "unknown".into());
    let date = output("git", &["log", "-1", "--format=%cs"])
        .unwrap_or_else(|| "unknown".into());

    // rustc --version --verbose exposes labelled fields we can parse reliably.
    let verbose = output("rustc", &["--version", "--verbose"]).unwrap_or_default();
    let field = |key: &str| -> String {
        verbose
            .lines()
            .find_map(|l| l.trim().strip_prefix(&format!("{key}: ")))
            .unwrap_or("unknown")
            .to_string()
    };
    let rustc_release = field("release");
    let rustc_hash: String = field("commit-hash").chars().take(8).collect();
    let rustc_date = field("commit-date");
    let rustc = if rustc_release == "unknown" {
        "unknown".to_string()
    } else {
        format!("{rustc_release} ({rustc_hash} {rustc_date})")
    };

    let target = std::env::var("TARGET").unwrap_or_else(|_| "unknown".into());
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_else(|_| "unknown".into());
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_else(|_| "unknown".into());
    let debug = std::env::var("PROFILE").map(|p| p == "debug").unwrap_or(false);

    for (key, value) in [
        ("DS_HASH", hash),
        ("DS_DATE", date),
        ("DS_RUSTC", rustc),
        ("DS_TARGET", target),
        ("DS_PLATFORM", format!("{os}-{arch}")),
        ("DS_DEBUG", debug.to_string()),
    ] {
        println!("cargo:rustc-env={key}={value}");
    }

    // Re-run when the checked-out commit changes. HEAD alone is not enough:
    // on a new commit within the same branch HEAD (a symref) keeps the same
    // content, so also watch refs/ — the ref file that actually changes.
    println!("cargo:rerun-if-changed=.git/HEAD");
    println!("cargo:rerun-if-changed=.git/refs");
}
