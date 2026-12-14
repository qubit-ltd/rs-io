// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::collections::BTreeSet;

const ENGLISH_GUIDE: &str = include_str!("../doc/user_guide.md");
const CHINESE_GUIDE: &str = include_str!("../doc/user_guide.zh_CN.md");

fn package_series() -> String {
    format!(
        "{}.{}",
        env!("CARGO_PKG_VERSION_MAJOR"),
        env!("CARGO_PKG_VERSION_MINOR")
    )
}

fn check_document(document: &str) -> Result<(), String> {
    let series = package_series();
    let rust_version = env!("CARGO_PKG_RUST_VERSION");
    let introduction = document.lines().take(8).collect::<Vec<_>>().join("\n");
    if !introduction.contains(&format!("qubit-io {series}")) {
        return Err(format!("guide introduction must name qubit-io {series}"));
    }
    if !introduction.contains(&format!("Rust {rust_version}")) {
        return Err(format!("guide introduction must require Rust {rust_version}"));
    }

    let mut declarations = Vec::new();
    let mut rest = document;
    while let Some(start) = rest.find("qubit-io =") {
        let declaration = &rest[start..];
        let end = declaration
            .find('}')
            .map_or_else(|| declaration.find('\n').unwrap_or(declaration.len()), |i| i + 1);
        declarations.push(&declaration[..end]);
        rest = &declaration[end..];
    }
    if declarations.len() != 4 {
        return Err(format!(
            "expected exactly four qubit-io install declarations, found {}",
            declarations.len()
        ));
    }

    let mut supported = BTreeSet::new();
    for declaration in declarations {
        let version = if let Some(version) = declaration
            .split_once("version = \"")
            .and_then(|(_, s)| s.split_once('"').map(|(v, _)| v))
        {
            version
        } else if let Some(version) = declaration
            .split_once("qubit-io = \"")
            .and_then(|(_, s)| s.split_once('"').map(|(v, _)| v))
        {
            version
        } else {
            return Err(format!("install declaration has no readable version: {declaration}"));
        };
        if !(version == series || version.starts_with(&format!("{series}."))) {
            return Err(format!(
                "install declaration version {version} is outside current package series {series}"
            ));
        }
        let kind = if declaration.contains("features = [\"digest\"]") {
            "digest"
        } else if declaration.contains("features = [\"tokio\"]") {
            "tokio"
        } else if declaration.contains("features = [\"futures-io\"]") {
            "futures-io"
        } else {
            "default"
        };
        if !supported.insert(kind) {
            return Err(format!("duplicate {kind} install declaration"));
        }
    }
    let expected = ["default", "digest", "futures-io", "tokio"]
        .into_iter()
        .collect::<BTreeSet<_>>();
    if supported != expected {
        return Err(format!(
            "install declarations must cover {expected:?}, found {supported:?}"
        ));
    }
    Ok(())
}

#[test]
fn test_both_guides_match_package_versions() {
    check_document(ENGLISH_GUIDE).unwrap_or_else(|error| panic!("English guide: {error}"));
    check_document(CHINESE_GUIDE).unwrap_or_else(|error| panic!("Chinese guide: {error}"));
}

#[test]
fn test_reports_outdated_install_version_clearly() {
    let normalized = ENGLISH_GUIDE
        .replace("0.19.1", "0.20.0")
        .replace("qubit-io 0.19", "qubit-io 0.20");
    let copied = normalized.replacen("qubit-io = \"0.20.0\"", "qubit-io = \"9.8.7\"", 1);
    let error = check_document(&copied).expect_err("outdated install version should fail");
    assert!(error.contains("9.8.7"), "unexpected error: {error}");
    assert!(error.contains(&package_series()), "unexpected error: {error}");
}

#[test]
fn test_reports_outdated_rust_requirement_clearly() {
    let normalized = ENGLISH_GUIDE
        .replace("0.19.1", "0.20.0")
        .replace("qubit-io 0.19", "qubit-io 0.20");
    let copied = normalized.replacen("Rust 1.100.1", "Rust 0.0", 1);
    let error = check_document(&copied).expect_err("outdated Rust requirement should fail");
    assert!(error.contains("Rust"), "unexpected error: {error}");
    assert!(
        error.contains(env!("CARGO_PKG_RUST_VERSION")),
        "unexpected error: {error}"
    );
}
