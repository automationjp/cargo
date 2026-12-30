mod help;

#[cfg(unix)]
mod build_space {
    use cargo_test_support::{basic_manifest, project, str};

    use crate::prelude::*;

    #[cargo_test]
    fn report_without_building() {
        let p = project()
            .file("Cargo.toml", &basic_manifest("foo", "0.0.0"))
            .file("src/lib.rs", "")
            .build();
        let output = p.root().join("missing-out");
        let build = p.root().join("missing-build");
        p.cargo("report build-space --limit-bytes 0")
            .env("CARGO_TARGET_DIR", &output)
            .env("CARGO_BUILD_BUILD_DIR", &build)
            .with_stdout_data(str![[r#"
allocated_bytes=0 logical_bytes=0 incremental_bytes=0 incremental_exclusive_bytes=0 over_budget_bytes=0

"#]])
            .run();
        assert!(!output.exists());
        assert!(!build.exists());
    }
}
