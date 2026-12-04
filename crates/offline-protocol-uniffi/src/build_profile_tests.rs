//! Which profile each shipped library is built with (ADR 0029).
//!
//! The iOS and Android libraries are built with `mobile`, which is `release`
//! optimised for size and still unwinding. Nothing in a build fails when a
//! command keeps `--release` or a profile gains `panic = "abort"`: the first
//! ships a library twice the size, the second turns every `catch_unwind` in
//! the SDK into the end of the host application's process. Until 0.29.0 the
//! documents said the mobile library aborted on a panic while every build
//! used `release`, and nothing caught either half.

use std::path::{Path, PathBuf};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(path: &str) -> String {
    std::fs::read_to_string(repo().join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// The `key = value` lines of one `[section]` of a manifest, as written.
fn section(text: &str, name: &str) -> Option<Vec<(String, String)>> {
    let header = format!("[{name}]");
    let mut found = None;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            if line == header {
                found = Some(Vec::new());
            } else if found.is_some() {
                break;
            }
            continue;
        }
        if let (Some(keys), Some((k, v))) = (found.as_mut(), line.split_once('=')) {
            if !line.starts_with('#') {
                keys.push((k.trim().to_owned(), v.trim().to_owned()));
            }
        }
    }
    found
}

/// Shell commands with their `\` continuations joined.
fn commands(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    for line in text.lines() {
        let line = line.trim();
        match line.strip_suffix('\\') {
            Some(head) => {
                current.push_str(head);
                current.push(' ');
            }
            None => {
                current.push_str(line);
                out.push(std::mem::take(&mut current));
            }
        }
    }
    out
}

fn builds_of_the_library(text: &str) -> Vec<String> {
    commands(text)
        .into_iter()
        .filter(|c| c.contains("cargo build") && c.contains("offline-protocol-uniffi"))
        .collect()
}

#[test]
fn the_mobile_profile_optimises_for_size_and_unwinds() {
    let manifest = read("Cargo.toml");
    let mobile = section(&manifest, "profile.mobile").expect("the workspace defines `mobile`");
    let get = |key: &str| {
        mobile
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    };
    assert_eq!(get("inherits"), Some("\"release\""));
    assert_eq!(get("opt-level"), Some("\"s\""));
    assert!(
        matches!(get("panic"), None | Some("\"unwind\"")),
        "`panic = \"abort\"` in the mobile profile ends the host app's process on any \
         panic: the event handler isolation, the telemetry sink dispatch, the document \
         import and UniFFI's panic-to-exception conversion are all `catch_unwind`"
    );
    let release = section(&manifest, "profile.release").expect("the workspace defines `release`");
    assert!(
        release.iter().any(|(k, v)| k == "lto" && v == "true"),
        "`mobile` inherits its link-time optimisation from `release`"
    );
    // `mobile` names no `panic` of its own, so it takes `release`'s: an abort
    // written there passes the check above and still ships on every phone,
    // and on every desktop library the C binding's K4 needs unwinding in.
    assert!(
        release
            .iter()
            .all(|(k, v)| k != "panic" || v == "\"unwind\""),
        "`mobile` inherits `panic` from `release`, and the desktop libraries use \
         `release` itself: an abort there ends the host's process on any panic"
    );
    assert!(
        section(&manifest, "profile.minisize").is_none(),
        "`minisize` was never used by a build, and its `panic = \"abort\"` is what the \
         documents wrongly said shipped; the mobile libraries use `mobile`"
    );
}

#[test]
fn the_mobile_libraries_are_built_with_the_mobile_profile() {
    for path in [
        "bindings/react-native/scripts/build-uniffi-ios.sh",
        "bindings/react-native/scripts/build-uniffi-android.sh",
    ] {
        let builds = builds_of_the_library(&read(path));
        assert!(!builds.is_empty(), "{path} no longer builds the library");
        for build in builds {
            assert!(
                build.contains("--profile mobile"),
                "{path}: a mobile library is built with `--profile mobile`: {build}"
            );
        }
    }

    // The release workflow builds iOS through the script above, Android
    // itself (the build without the C binding), and the desktop libraries.
    let release = read(".github/workflows/release.yml");
    assert!(release.contains("run: bash scripts/build-uniffi-ios.sh"));
    let builds = builds_of_the_library(&release);
    let (android, desktop): (Vec<_>, Vec<_>) = builds
        .into_iter()
        .partition(|b| b.contains("--no-default-features"));
    assert_eq!(android.len(), 1, "one Android build: {android:?}");
    assert!(
        android[0].contains("--profile mobile"),
        "the Android release build uses `--profile mobile`: {}",
        android[0]
    );
    assert!(desktop.len() >= 3, "the desktop builds: {desktop:?}");
    for build in desktop {
        assert!(
            build.contains("--release"),
            "the desktop libraries and the wheels are built with `release`, for \
             speed over size (ADR 0029): {build}"
        );
    }

    // CI's one iOS build on a pull request, for the Swift package job.
    let ci = read(".github/workflows/ci.yml");
    let simulator = ci
        .find("TARGET=aarch64-apple-ios-sim")
        .expect("the Swift package job builds a simulator slice");
    let build = builds_of_the_library(&ci[simulator..])
        .into_iter()
        .next()
        .expect("a build follows the target choice");
    assert!(
        build.contains("--profile mobile"),
        "CI builds the iOS library the release ships: {build}"
    );
}

#[test]
fn the_documented_mobile_builds_use_the_mobile_profile() {
    // The commands a person copies. Nothing builds from them, so nothing
    // fails when one goes back to `--release`; the library it produces is the
    // opt-level 3 one, a third larger than the one the release ships.
    let mobile_triple = |s: &str| s.contains("-apple-ios") || s.contains("-android");
    for path in [
        "QUICKSTART.md",
        "CLAUDE.md",
        "docs/ios-integration.md",
        "docs/android-integration.md",
        "bindings/swift/README.md",
    ] {
        let text = read(path);
        assert!(
            text.contains("--profile mobile"),
            "{path} no longer documents a mobile build; drop it from this list"
        );
        for build in commands(&text)
            .into_iter()
            .filter(|c| c.contains("cargo build") && mobile_triple(c))
        {
            assert!(
                build.contains("--profile mobile"),
                "{path}: a documented iOS or Android build uses `--profile mobile`: {build}"
            );
        }
        for line in text.lines().filter(|l| mobile_triple(l)) {
            assert!(
                !line.contains("/release/"),
                "{path}: an iOS or Android library is under `target/<triple>/mobile/`: {line}"
            );
        }
    }
}

/// Whether a build command turns on `feature` with `--features`.
fn turns_on(build: &str, feature: &str) -> bool {
    build
        .split_whitespace()
        .collect::<Vec<_>>()
        .windows(2)
        .filter(|w| w[0] == "--features")
        // A word may close the array a script builds its command in.
        .flat_map(|w| w[1].trim_end_matches(')').trim_matches('"').split(','))
        .any(|f| f == feature)
}

#[test]
fn the_shipped_mobile_and_python_libraries_carry_the_webrtc_direct_listener() {
    // ADR 0039, decision 10: the feature is off in the crate and on in the
    // iOS, Android and Python libraries the release ships. A build that
    // drops it still compiles, links and passes every binding's tests (each
    // method exists either way), and ships a library whose
    // `webrtc_direct_open` refuses on every device.
    for path in [
        "bindings/react-native/scripts/build-uniffi-ios.sh",
        "bindings/react-native/scripts/build-uniffi-android.sh",
        "bindings/python/scripts/build-desktop.sh",
    ] {
        let text = read(path);
        let builds: Vec<String> = builds_of_the_library(&text);
        // build-desktop.sh assembles its command in an array.
        let builds = if builds.is_empty() {
            commands(&text)
                .into_iter()
                .filter(|c| {
                    c.contains("CARGO_ARGS=(build") && c.contains("offline-protocol-uniffi")
                })
                .collect()
        } else {
            builds
        };
        assert!(!builds.is_empty(), "{path} no longer builds the library");
        for build in builds {
            assert!(
                turns_on(&build, "webrtc-direct"),
                "{path}: a shipped library is built with `--features webrtc-direct`: {build}"
            );
        }
    }

    // The release builds Android itself, and the desktop libraries the wheels
    // are made from, each for a named target. The Java and Ruby jobs build a
    // library for their tests only, with no target, and ship none.
    let release = read(".github/workflows/release.yml");
    let shipped: Vec<String> = builds_of_the_library(&release)
        .into_iter()
        .filter(|b| b.contains("--target"))
        .collect();
    assert!(
        shipped.len() >= 4,
        "Android and three desktop builds: {shipped:?}"
    );
    for build in shipped {
        assert!(
            turns_on(&build, "webrtc-direct"),
            "release.yml: a shipped library is built with `--features webrtc-direct`: {build}"
        );
    }

    // CI's one iOS build on a pull request is the library the release ships,
    // so the minimum-OS gate after it covers the listener too.
    let ci = read(".github/workflows/ci.yml");
    let simulator = ci
        .find("TARGET=aarch64-apple-ios-sim")
        .expect("the Swift package job builds a simulator slice");
    let build = builds_of_the_library(&ci[simulator..])
        .into_iter()
        .next()
        .expect("a build follows the target choice");
    assert!(
        turns_on(&build, "webrtc-direct"),
        "CI builds the iOS library the release ships: {build}"
    );
}

/// The non-comment lines of a workflow or script that select a nightly
/// compiler, or unlock nightly features on a stable one.
fn nightly_lines(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#'))
        .filter(|line| {
            line.to_ascii_lowercase().contains("nightly") || line.contains("RUSTC_BOOTSTRAP")
        })
        .map(str::to_owned)
        .collect()
}

/// Every file under `dir`, recursively.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(files_under(&path));
        } else {
            out.push(path);
        }
    }
    out
}

#[test]
fn the_nightly_detector_sees_each_way_a_build_selects_nightly() {
    // Negative control for the guard below: a detector that matches nothing
    // passes on every repository.
    for line in [
        "- uses: dtolnay/rust-toolchain@nightly",
        "toolchain: nightly-2026-11-01",
        "cargo +nightly build -p offline-protocol-uniffi",
        "RUSTC_BOOTSTRAP=1 cargo build",
    ] {
        assert_eq!(nightly_lines(line).len(), 1, "{line}");
    }
    assert!(nightly_lines("# a nightly toolchain is used by fuzz.yml only").is_empty());
    assert!(nightly_lines("- uses: dtolnay/rust-toolchain@stable").is_empty());
}

#[test]
fn no_shipped_library_is_built_on_nightly_while_the_dalek_waiver_stands() {
    // deny.toml waives RUSTSEC-2026-0620 for curve25519-dalek 4.1.3 on one
    // ground: its AVX-512 backend, the code the advisory is about, compiles
    // only when the build script detects a nightly compiler. A release job
    // moved to nightly still builds, links and passes every test, and ships
    // that backend. The fuzzer is the one nightly user, and ships nothing.
    if !read("deny.toml").contains("RUSTSEC-2026-0620") {
        return;
    }
    for name in ["rust-toolchain", "rust-toolchain.toml"] {
        if let Ok(text) = std::fs::read_to_string(repo().join(name)) {
            assert!(
                nightly_lines(&text).is_empty(),
                "{name} pins nightly while deny.toml waives RUSTSEC-2026-0620"
            );
        }
    }
    let mut files = files_under(&repo().join(".github/workflows"));
    for dir in [
        "scripts",
        "bindings/react-native/scripts",
        "bindings/python/scripts",
    ] {
        files.extend(files_under(&repo().join(dir)));
    }
    assert!(
        files.iter().any(|f| f.ends_with("release.yml")),
        "the guard no longer reads the release workflow"
    );
    for file in files {
        if file.ends_with("fuzz.yml") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        let found = nightly_lines(&text);
        assert!(
            found.is_empty(),
            "{}: selects nightly while deny.toml waives RUSTSEC-2026-0620 on the \
             ground that no shipped library is built on nightly: {found:?}",
            file.display()
        );
    }
}
