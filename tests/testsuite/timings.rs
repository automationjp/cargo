//! Tests for --timings.

use cargo_test_support::basic_manifest;
use cargo_test_support::project;
use cargo_test_support::registry::Package;
use cargo_test_support::str;

use crate::prelude::*;

#[cargo_test]
fn timings_works() {
    Package::new("dep", "0.1.0").publish();

    let p = project()
        .file(
            "Cargo.toml",
            r#"
            [package]
            name = "foo"
            version = "0.1.0"
            edition = "2015"

            [dependencies]
            dep = "0.1"
            "#,
        )
        .file("src/lib.rs", "")
        .file("src/main.rs", "fn main() {}")
        .file("tests/t1.rs", "")
        .file("examples/ex1.rs", "fn main() {}")
        .build();

    p.cargo("build --all-targets --timings")
        .with_stderr_data(str![[r#"
[UPDATING] `dummy-registry` index
[LOCKING] 1 package to highest compatible version
[DOWNLOADING] crates ...
[DOWNLOADED] dep v0.1.0 (registry `dummy-registry`)
[COMPILING] dep v0.1.0
[COMPILING] foo v0.1.0 ([ROOT]/foo)
      Timing report saved to [ROOT]/foo/target/cargo-timings/cargo-timing-[..].html
[FINISHED] `dev` profile [unoptimized + full debuginfo] target(s) in [ELAPSED]s

"#]])
        .run();

    p.cargo("clean").run();

    p.cargo("test --timings").run();

    p.cargo("clean").run();

    p.cargo("check --timings").run();

    p.cargo("clean").run();

    p.cargo("doc --timings").run();
}

#[cargo_test]
fn doc_test_units_not_reported() {
    // Doctest should not show up as zero-duration rows.
    // See https://github.com/rust-lang/cargo/issues/17212.
    let p = project()
        .file("Cargo.toml", &basic_manifest("foo", "0.0.0"))
        .file(
            "src/lib.rs",
            r#"
            /// ```
            /// assert_eq!(foo::add(1, 2), 3);
            /// ```
            pub fn add(a: u64, b: u64) -> u64 {
                a + b
            }
            "#,
        )
        .build();

    p.cargo("test --timings").run();

    let html = p.read_file("target/cargo-timings/cargo-timing.html");

    assert!(html.contains(r#"\"lib\" (test)"#));
    assert!(!html.contains("(doc test)"));
}

#[cargo_test]
fn fresh_units_not_reported() {
    // A rebuild where nothing is dirty should report no units,
    // rather than a zero-duration row for every fresh unit.
    // See https://github.com/rust-lang/cargo/issues/17212.
    let p = project()
        .file("Cargo.toml", &basic_manifest("foo", "0.0.0"))
        .file("src/lib.rs", "")
        .build();

    p.cargo("build --timings").run();
    let html = p.read_file("target/cargo-timings/cargo-timing.html");
    assert!(html.contains(r#""name": "foo""#));

    p.cargo("build --timings").run();
    let html = p.read_file("target/cargo-timings/cargo-timing.html");
    assert!(html.contains("const UNIT_DATA = [];"));
}

#[cargo_test]
fn report_generated_without_any_units() {
    // `cargo test --timings` with nothing to build should still generate
    // a report instead of failing with "no timing data found in log".
    // See https://github.com/rust-lang/cargo/issues/17212.
    let p = project()
        .file(
            "Cargo.toml",
            r#"
            [package]
            name = "foo"
            version = "0.0.0"
            edition = "2015"

            [lib]
            test = false
            doctest = false
            "#,
        )
        .file("src/lib.rs", "")
        .build();

    p.cargo("test --timings")
        .with_stderr_data(str![[r#"
      Timing report saved to [ROOT]/foo/target/cargo-timings/cargo-timing-[..].html
[FINISHED] `test` profile [unoptimized + full debuginfo] target(s) in [ELAPSED]s

"#]])
        .run();

    let html = p.read_file("target/cargo-timings/cargo-timing.html");
    assert!(html.contains("const UNIT_DATA = [];"));
}

/// Test that peak memory is reported when `--timings` is used.
///
/// Peak memory reporting relies on OS-specific APIs.
#[cfg(not(any(target_os = "solaris", target_os = "illumos")))] // `libc::wait4` is not available.
#[cargo_test]
fn peak_memory_reported() {
    let p = project()
        .file("Cargo.toml", &basic_manifest("foo", "0.0.0"))
        .file("src/lib.rs", "")
        .build();

    p.cargo("build --timings").run();

    let html = p.read_file("target/cargo-timings/cargo-timing.html");
    // Assert that peak memory was captured and that the memory column is rendered.
    assert!(html.contains(r#""peak_memory": "#));
    assert!(!html.contains(r#""peak_memory": null"#));
    assert!(html.contains(r#"<th title="Peak memory (RSS)">Memory</th>"#));
}

/// Peak memory is reported even for a unit whose compilation fails
#[cfg(not(any(target_os = "solaris", target_os = "illumos")))] // `libc::wait4` is not available.
#[cargo_test]
fn peak_memory_reported_on_failure() {
    let p = project()
        .file("Cargo.toml", &basic_manifest("foo", "0.0.0"))
        .file("src/lib.rs", "this is not valid rust")
        .build();

    p.cargo("build --timings")
        .with_status(101)
        .with_stderr_contains("[ERROR] could not compile `foo` [..]")
        .run();

    let html = p.read_file("target/cargo-timings/cargo-timing.html");
    assert!(html.contains(r#""peak_memory": "#));
    assert!(!html.contains(r#""peak_memory": null"#));
    assert!(html.contains(r#"<th title="Peak memory (RSS)">Memory</th>"#));
}

#[cargo_test]
fn metadata_and_link_consumers_are_reported_separately() {
    // Both jobs depend only on shared. The library can start with its
    // metadata, whereas the executable must wait for the object code.
    let consumer = |name: &str| {
        format!(
            r#"
            [package]
            name = "{name}"
            version = "0.1.0"
            edition = "2021"

            [dependencies]
            shared = {{ path = "../shared" }}
            "#
        )
    };
    let p = project()
        .file(
            "Cargo.toml",
            r#"
            [workspace]
            resolver = "2"
            members = ["shared", "reader", "app"]
            "#,
        )
        .file("shared/Cargo.toml", &basic_manifest("shared", "0.1.0"))
        .file("shared/src/lib.rs", "pub fn value() -> u8 { 42 }")
        .file("reader/Cargo.toml", &consumer("reader"))
        .file(
            "reader/src/lib.rs",
            "pub fn read() -> u8 { shared::value() }",
        )
        .file("app/Cargo.toml", &consumer("app"))
        .file(
            "app/src/main.rs",
            "fn main() { assert_eq!(shared::value(), 42); }",
        )
        .build();

    fn units(html: &str) -> Vec<serde_json::Value> {
        let (_, data) = html.split_once("const UNIT_DATA = ").unwrap();
        serde_json::Deserializer::from_str(data)
            .into_iter()
            .next()
            .unwrap()
            .unwrap()
    }

    let command = "build -p reader -p app --timings -j 1";
    let report = "target/cargo-timings/cargo-timing.html";
    p.cargo(command).run();
    let rows = units(&p.read_file(report));
    assert_eq!(rows.len(), 3);
    let row = |name: &str| rows.iter().find(|row| row["name"] == name).unwrap();
    let shared = row("shared");
    let reader = row("reader")["i"].as_u64().unwrap();
    let app = row("app")["i"].as_u64().unwrap();
    assert_ne!(reader, app);
    assert_eq!(shared["unblocked_rmeta_units"], serde_json::json!([reader]));
    assert_eq!(shared["unblocked_units"], serde_json::json!([app]));

    // A fresh producer still releases the changed job. Its old edges and
    // the unchanged executable must not appear in the new report.
    p.change_file(
        "reader/src/lib.rs",
        "pub fn read() -> u8 { shared::value() + 1 }",
    );
    p.cargo(command).run();
    let rows = units(&p.read_file(report));
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["name"], "reader");
    assert_eq!(rows[0]["unblocked_rmeta_units"], serde_json::json!([]));
    assert_eq!(rows[0]["unblocked_units"], serde_json::json!([]));
}
