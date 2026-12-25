use std::{
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

/// Convert Unix epoch seconds to `(year, month, day, hour, minute)` in UTC
/// using Howard Hinnant's civil-from-days algorithm (zero external crates).
fn format_utc_timestamp(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let sod = secs % 86_400;
    let hour = sod / 3_600;
    let min = (sod % 3_600) / 60;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    format!("{year:04}-{m:02}-{d:02} {hour:02}:{min:02}Z")
}

fn emit_build_metadata() {
    println!("cargo:rerun-if-env-changed=DCC_BUDDY_BUILD_LABEL");
    println!("cargo:rerun-if-changed=../.git/HEAD");
    println!("cargo:rerun-if-changed=../.git/logs/HEAD");

    let sha = Command::new("git")
        .args(["rev-parse", "--short=7", "HEAD"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "dev".to_owned());
    println!("cargo:rustc-env=DCC_BUDDY_GIT_SHA={sha}");

    let built_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| format_utc_timestamp(d.as_secs()))
        .unwrap_or_default();
    println!("cargo:rustc-env=DCC_BUDDY_BUILD_TIME={built_at}");

    let label = std::env::var("DCC_BUDDY_BUILD_LABEL")
        .unwrap_or_default()
        .trim()
        .to_owned();
    println!("cargo:rustc-env=DCC_BUDDY_BUILD_LABEL={label}");
}

fn main() {
    emit_build_metadata();
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rustc-link-arg=-Wl,-rpath,$ORIGIN/lib");
        return;
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        // The signed bundle carries its pinned ONNX dylibs beside the client.
        println!("cargo:rustc-link-arg=-Wl,-rpath,@executable_path");
        return;
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    println!("cargo:rerun-if-changed=assets/app.ico");
    winresource::WindowsResource::new()
        .set_icon("assets/app.ico")
        .set("ProductName", "DCC Buddy")
        .set("FileDescription", "DCC Buddy Voice")
        .compile()
        .expect("compile DCC Buddy window resources");
}
