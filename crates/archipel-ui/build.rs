//! Embeds the application icon into the Windows executable, and the
//! commit the app is built from, for About Archipel:
//!
//! * `ARCHIPEL_COMMIT`: its short id;
//! * `ARCHIPEL_COMMIT_DATE`: its date, `2026-12-04 16:12 +0100`;
//! * `ARCHIPEL_RELEASED`: `1` when it carries the release tag `v<version>`.
//!
//! Each is empty when Git or the repository is missing (a build from a
//! source archive).

use std::process::Command;

fn main() -> Result<(), String> {
    println!("cargo:rerun-if-changed=archipel.rc");
    println!("cargo:rerun-if-changed=../../assets/logo/archipel.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile("archipel.rc", embed_resource::NONE)
            .manifest_optional()
            .map_err(|e| format!("failed to embed Windows resources: {e}"))?;
    }
    embed_commit();
    Ok(())
}

/// The output of `git args`, trimmed; `None` when it fails or is empty.
fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && !text.is_empty()).then_some(text)
}

/// Sets the `ARCHIPEL_COMMIT*` variables of the module docs.
fn embed_commit() {
    // Built again when HEAD moves (a commit, a checkout).
    if let Some(dir) = git(&["rev-parse", "--absolute-git-dir"]) {
        println!("cargo:rerun-if-changed={dir}/HEAD");
        println!("cargo:rerun-if-changed={dir}/logs/HEAD");
    }
    let commit = git(&["rev-parse", "--short=9", "HEAD"]).unwrap_or_default();
    let date = git(&[
        "log",
        "-1",
        "--format=%cd",
        "--date=format:%Y-%m-%d %H:%M %z",
    ])
    .unwrap_or_default();
    let tag = format!(
        "v{}",
        std::env::var("CARGO_PKG_VERSION").unwrap_or_default()
    );
    let released =
        git(&["tag", "--points-at", "HEAD"]).is_some_and(|tags| tags.lines().any(|t| t == tag));
    println!("cargo:rustc-env=ARCHIPEL_COMMIT={commit}");
    println!("cargo:rustc-env=ARCHIPEL_COMMIT_DATE={date}");
    println!(
        "cargo:rustc-env=ARCHIPEL_RELEASED={}",
        if released { "1" } else { "" }
    );
}
