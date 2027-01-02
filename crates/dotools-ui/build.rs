use std::{env, process::Command};

fn git(args: &[&str]) -> Option<String> {
    let result = Command::new("git").args(args).output().ok()?;
    result
        .status
        .success()
        .then(|| String::from_utf8_lossy(&result.stdout).trim().to_owned())
}

fn main() {
    for key in [
        "SOURCE_DATE_EPOCH",
        "GITHUB_REF_TYPE",
        "GITHUB_ACTIONS",
        "GITHUB_SHA",
    ] {
        println!("cargo:rerun-if-env-changed={key}");
    }
    // Rebuild after commits in both normal checkouts and linked worktrees.
    println!("cargo:rerun-if-changed=build.rs");
    for name in [
        Some("HEAD".to_owned()),
        git(&["symbolic-ref", "-q", "HEAD"]),
    ]
    .into_iter()
    .flatten()
    {
        if let Some(path) = git(&["rev-parse", "--git-path", &name]) {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    let hash = git(&["rev-parse", "HEAD"])
        .or_else(|| env::var("GITHUB_SHA").ok())
        .filter(|sha| sha.len() >= 8 && sha.bytes().all(|b| b.is_ascii_hexdigit()));
    let channel = match (
        env::var("GITHUB_ACTIONS").as_deref(),
        env::var("GITHUB_REF_TYPE").as_deref(),
    ) {
        (Ok("true"), Ok("tag")) => "tag",
        (Ok("true"), _) => "ci",
        _ if hash.is_some() => "local",
        _ => "unknown",
    };
    let date = env::var("SOURCE_DATE_EPOCH")
        .ok()
        .and_then(|s| s.parse().ok())
        .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
        .unwrap_or_else(chrono::Utc::now);
    let short = hash.as_deref().map_or("unknown", |sha| &sha[..8]);
    println!(
        "cargo:rustc-env=DOTOOLS_BUILD={channel} · {short} · {}",
        date.format("%Y-%m-%d")
    );
}
