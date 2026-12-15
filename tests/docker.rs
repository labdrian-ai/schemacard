//! The image build sees only what the `Dockerfile` copies and `.dockerignore`
//! lets in. Every folder `Cargo.toml` packages for the build must reach it, or
//! the image fails to compile while `cargo build` passes (release-v0-4-2: the
//! askama templates were missing from the image).

use std::path::Path;

fn read(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// The top-level folders named by the `include` list of `Cargo.toml`.
fn packaged_folders() -> Vec<String> {
    let manifest = read("Cargo.toml");
    let line = manifest
        .lines()
        .find(|l| l.trim_start().starts_with("include = ["))
        .expect("Cargo.toml has an include list on one line");
    let mut folders: Vec<String> = line
        .split('"')
        .skip(1)
        .step_by(2)
        .filter_map(|p| {
            let (first, rest) = p.trim_start_matches('/').split_once('/')?;
            (!rest.is_empty()).then(|| first.to_string())
        })
        .collect();
    folders.sort();
    folders.dedup();
    folders
}

#[test]
fn every_packaged_folder_reaches_the_image_build() {
    let folders = packaged_folders();
    assert!(
        folders.contains(&"src".to_string()),
        "include names src: {folders:?}"
    );
    let dockerfile = read("Dockerfile");
    let ignore = read(".dockerignore");
    for folder in &folders {
        let copy = format!("COPY {folder} ./{folder}");
        assert!(
            dockerfile.lines().any(|l| l.trim() == copy),
            "the Dockerfile lacks `{copy}`"
        );
        let allow = format!("!/{folder}/");
        assert!(
            ignore.lines().any(|l| l.trim() == allow),
            ".dockerignore lacks `{allow}`"
        );
    }
}
