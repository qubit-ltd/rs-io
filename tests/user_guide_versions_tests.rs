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
const ENGLISH_README: &str = include_str!("../README.md");
const CHINESE_README: &str = include_str!("../README.zh_CN.md");

fn check_readme(document: &str, package_series: &str, rust_version: &str) -> Result<(), String> {
    let badge = format!("rust-{rust_version}+-blue.svg");
    if !document.lines().take(10).any(|line| line.contains(&badge)) {
        return Err(format!("README Rust badge does not contain {rust_version}"));
    }
    let installation = document
        .split_once("## Installation")
        .or_else(|| document.split_once("## 安装"))
        .ok_or_else(|| "README is missing its installation section".to_owned())?
        .1
        .lines()
        .take_while(|line| !line.starts_with("## "))
        .collect::<Vec<_>>()
        .join("\n");
    check_opening_version(&installation, "Rust ", "Rust", rust_version)?;
    let declaration = installation
        .lines()
        .find_map(|line| line.trim().strip_prefix("qubit-io = \""))
        .and_then(|line| line.split_once('"').map(|(version, _)| version))
        .ok_or_else(|| "README installation section is missing qubit-io TOML dependency".to_owned())?;
    if declaration != package_series {
        return Err(format!(
            "README dependency series is {declaration}; expected {package_series}"
        ));
    }
    Ok(())
}

fn check_document(document: &str, expected_package_series: &str, expected_rust_version: &str) -> Result<(), String> {
    if !valid_decimal_components(expected_package_series, &[2]) {
        return Err(format!("invalid expected package series {expected_package_series}"));
    }
    let mut series_components = expected_package_series.split('.');
    let major = series_components.next().unwrap_or_default();
    let minor = series_components.next().unwrap_or_default();

    let opening = document.lines().take(8).collect::<Vec<_>>().join("\n");
    check_opening_version(&opening, "qubit-io ", "package series", expected_package_series)?;
    check_opening_version(&opening, "Rust ", "Rust", expected_rust_version)?;

    let mut declarations = Vec::new();
    let mut in_toml_fence = false;
    for line in document.lines() {
        let trimmed = line.trim();
        if !in_toml_fence {
            if trimmed == "```toml" {
                in_toml_fence = true;
            }
        } else if trimmed.starts_with("```") {
            in_toml_fence = false;
        } else if let Some(declaration) = trimmed.strip_prefix("qubit-io")
            && declaration.trim_start().starts_with('=')
        {
            declarations.push(trimmed);
        }
    }
    if declarations.len() != 4 {
        return Err(format!(
            "expected exactly four qubit-io install declarations in TOML fences, found {}",
            declarations.len()
        ));
    }

    let mut supported = BTreeSet::new();
    for declaration in declarations {
        let (version, features) = parse_declaration(declaration)?;
        if !valid_decimal_components(&version, &[2, 3]) {
            return Err(format!("invalid install declaration version {version}"));
        }
        let components = version.split('.').collect::<Vec<_>>();
        if components[0] != major || components[1] != minor {
            return Err(format!(
                "install declaration version {version} is outside current package series {expected_package_series}"
            ));
        }
        let kind = match features.as_str() {
            "digest" => "digest",
            "tokio" => "tokio",
            "futures-io" => "futures-io",
            "" => "default",
            other => return Err(format!("unexpected qubit-io features {other}")),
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

fn check_opening_version(opening: &str, marker: &str, field: &str, expected: &str) -> Result<(), String> {
    let actual = opening
        .match_indices(marker)
        .map(|(start, _)| {
            opening[start + marker.len()..]
                .chars()
                .take_while(|character| character.is_ascii_alphanumeric() || matches!(*character, '.' | '-' | '+'))
                .collect::<String>()
        })
        .filter(|version| !version.is_empty())
        .filter(|version| version.starts_with(|character: char| character.is_ascii_digit()) && version.contains('.'))
        .collect::<BTreeSet<_>>();
    match actual.len() {
        0 => Err(format!("guide opening is missing {field}; expected {expected}")),
        1 => {
            let actual = actual.into_iter().next().expect("one opening version");
            if actual == expected {
                Ok(())
            } else {
                Err(format!("guide opening {field} is {actual}; expected {expected}"))
            }
        }
        _ => Err(format!(
            "guide opening {field} conflict: found {actual:?}; expected {expected}"
        )),
    }
}

fn parse_declaration(declaration: &str) -> Result<(String, String), String> {
    let (_, value) = declaration
        .split_once('=')
        .ok_or_else(|| format!("install declaration has no value: {declaration}"))?;
    let value = value.trim();
    if let Some(value) = value.strip_prefix('"') {
        let (version, tail) = value
            .split_once('"')
            .ok_or_else(|| format!("unterminated install version: {declaration}"))?;
        if !tail.trim().is_empty() {
            return Err(format!("extra text after direct version: {declaration}"));
        }
        return Ok((version.to_owned(), String::new()));
    }
    let table = value
        .strip_prefix('{')
        .and_then(|value| value.strip_suffix('}'))
        .ok_or_else(|| format!("expected direct string or inline table: {declaration}"))?;
    let mut versions = Vec::new();
    let mut feature_sets = Vec::new();
    for field in table.split(',') {
        let (key, value) = field
            .split_once('=')
            .ok_or_else(|| format!("invalid inline table field: {field}"))?;
        let key = key.trim();
        let value = value.trim();
        if key == "version" {
            versions.push(
                parse_quoted(value)
                    .ok_or_else(|| format!("inline-table version must be one quoted string: {declaration}"))?,
            );
        } else if key == "features" {
            feature_sets
                .push(parse_features(value).ok_or_else(|| format!("invalid inline-table features: {declaration}"))?);
        } else {
            return Err(format!("unsupported inline-table key {key}: {declaration}"));
        }
    }
    if versions.len() != 1 {
        return Err(format!(
            "inline table must contain exactly one version, found {}: {declaration}",
            versions.len()
        ));
    }
    if feature_sets.len() > 1 {
        return Err(format!("duplicate features field: {declaration}"));
    }
    Ok((versions.remove(0), feature_sets.pop().unwrap_or_default()))
}

fn parse_quoted(value: &str) -> Option<String> {
    let value = value.strip_prefix('"')?;
    let (text, tail) = value.split_once('"')?;
    tail.trim().is_empty().then(|| text.to_owned())
}

fn parse_features(value: &str) -> Option<String> {
    let value = value.strip_prefix('[')?.strip_suffix(']')?.trim();
    if value.is_empty() {
        return Some(String::new());
    }
    let feature = parse_quoted(value)?;
    matches!(feature.as_str(), "digest" | "tokio" | "futures-io").then_some(feature)
}

fn valid_decimal_components(version: &str, allowed_lengths: &[usize]) -> bool {
    let components = version.split('.').collect::<Vec<_>>();
    allowed_lengths.contains(&components.len())
        && components.iter().all(|component| {
            !component.is_empty()
                && component.bytes().all(|byte| byte.is_ascii_digit())
                && (component == &"0" || !component.starts_with('0'))
                && component.parse::<u64>().is_ok()
        })
}

#[test]
fn test_both_real_guides_match_package_metadata() {
    let package_series = format!(
        "{}.{}",
        env!("CARGO_PKG_VERSION_MAJOR"),
        env!("CARGO_PKG_VERSION_MINOR")
    );
    let rust_version = env!("CARGO_PKG_RUST_VERSION");
    check_document(ENGLISH_GUIDE, &package_series, rust_version)
        .unwrap_or_else(|error| panic!("English guide: {error}"));
    check_document(CHINESE_GUIDE, &package_series, rust_version)
        .unwrap_or_else(|error| panic!("Chinese guide: {error}"));
}

#[test]
fn test_both_readmes_match_package_metadata() {
    let package_series = format!(
        "{}.{}",
        env!("CARGO_PKG_VERSION_MAJOR"),
        env!("CARGO_PKG_VERSION_MINOR")
    );
    let rust_version = env!("CARGO_PKG_RUST_VERSION");
    check_readme(ENGLISH_README, &package_series, rust_version)
        .unwrap_or_else(|error| panic!("English README: {error}"));
    check_readme(CHINESE_README, &package_series, rust_version)
        .unwrap_or_else(|error| panic!("Chinese README: {error}"));
}

#[test]
fn test_readme_version_drift_fixtures_are_rejected() {
    let package_series = format!(
        "{}.{}",
        env!("CARGO_PKG_VERSION_MAJOR"),
        env!("CARGO_PKG_VERSION_MINOR")
    );
    let rust_version = env!("CARGO_PKG_RUST_VERSION");
    for document in [ENGLISH_README, CHINESE_README] {
        let stale_badge = document.replace(&format!("rust-{rust_version}+"), "rust-1.0+");
        assert_ne!(stale_badge, document);
        assert!(check_readme(&stale_badge, &package_series, rust_version).is_err());

        let stale_dependency = document.replace(&format!("qubit-io = \"{package_series}\""), "qubit-io = \"9.9\"");
        assert_ne!(stale_dependency, document);
        assert!(check_readme(&stale_dependency, &package_series, rust_version).is_err());

        let stale_installation = document.replace(&format!("Rust {rust_version}"), "Rust 1.0");
        assert_ne!(stale_installation, document);
        assert!(check_readme(&stale_installation, &package_series, rust_version).is_err());
    }
}

fn version_fixture(package_series: &str, rust_version: &str, install_version: &str) -> String {
    format!(
        "# Guide\n\nThis guide covers qubit-io {package_series} and requires Rust {rust_version} or later.\n\n```toml\nqubit-io = \"{install_version}\"\n```\n\n```toml\nqubit-io = {{ version = \"{install_version}\", features = [\"digest\"] }}\n```\n\n```toml\nqubit-io = {{ version = \"{install_version}\", features = [\"tokio\"] }}\n```\n\n```toml\nqubit-io = {{ version = \"{install_version}\", features = [\"futures-io\"] }}\n```\n"
    )
}

#[test]
fn test_accepts_valid_future_package_and_rust_versions() {
    let future = version_fixture("0.21", "1.200.0", "0.21.7");
    check_document(&future, "0.21", "1.200.0").unwrap();
}

#[test]
fn test_rejects_conflicting_rust_versions_in_guide_opening() {
    let fixture = version_fixture("0.20", "1.100.10 and Rust 1.100.1", "0.20.0");
    let error = check_document(&fixture, "0.20", "1.100.1").unwrap_err();
    assert!(error.contains("Rust"), "diagnostic should name Rust: {error}");
    assert!(error.contains("conflict"), "diagnostic should name conflict: {error}");
    assert!(
        error.contains("1.100.10") && error.contains("1.100.1"),
        "diagnostic should include conflicting and expected versions: {error}"
    );
}

#[test]
fn test_rejects_opening_versions_with_conflicting_component_counts() {
    let rust_fixture = version_fixture("0.20", "1.100.1.0 and Rust 1.100.1", "0.20.0");
    let rust_error = check_document(&rust_fixture, "0.20", "1.100.1").unwrap_err();
    assert!(
        rust_error.contains("Rust conflict"),
        "unexpected diagnostic: {rust_error}"
    );
    assert!(
        rust_error.contains("1.100.1.0"),
        "diagnostic should include the extra-component token: {rust_error}"
    );

    let package_fixture =
        version_fixture("0.20", "1.100.1", "0.20.0").replacen("qubit-io 0.20", "qubit-io 0.20.1 and qubit-io 0.20", 1);
    let package_error = check_document(&package_fixture, "0.20", "1.100.1").unwrap_err();
    assert!(
        package_error.contains("package series conflict"),
        "unexpected diagnostic: {package_error}"
    );
    assert!(
        package_error.contains("0.20.1"),
        "diagnostic should include the extra-component token: {package_error}"
    );
}

#[test]
fn test_rejects_install_version_component_that_exceeds_u64() {
    let fixture = version_fixture("0.20", "1.100.1", "0.20.18446744073709551616");
    let error = check_document(&fixture, "0.20", "1.100.1").unwrap_err();
    assert!(
        error.contains("invalid install declaration version"),
        "diagnostic should name invalid numeric version: {error}"
    );
}

#[test]
fn test_rejects_invalid_version_fixtures() {
    let cases = [
        ("Rust 1.100.10", "0.20", "0.20", "1.100.10", "0.20.0"),
        ("Rust version suffix", "0.20", "0.20", "1.100.1-beta", "0.20.0"),
        (
            "Rust version build suffix",
            "0.20",
            "0.20",
            "1.100.1+metadata",
            "0.20.0",
        ),
        ("different full package series", "0.20", "0.21", "1.100.1", "0.20.0"),
        ("invalid version text", "0.20", "0.20", "1.100.1", "0.20.invalid"),
        ("extra version component", "0.20", "0.20", "1.100.1", "0.20.0.1"),
    ];
    for (label, expected_series, actual_series, actual_rust, install_version) in cases {
        let fixture = version_fixture(actual_series, actual_rust, install_version);
        assert!(
            check_document(&fixture, expected_series, "1.100.1").is_err(),
            "fixture should fail: {label}"
        );
    }
}

#[test]
fn test_rejects_invalid_inline_table_fields() {
    let fixture = version_fixture("0.20", "1.100.1", "0.20.0");
    let invalid_cases = [
        (
            "invalid TOML value",
            "version = \"0.20.0\", features",
            "version = @, features",
        ),
        (
            "unknown inline-table key",
            "version = \"0.20.0\", features",
            "version = \"0.20.0\", typo = @, features",
        ),
        (
            "unknown feature value",
            "features = [\"digest\"]",
            "features = [\"unknown\"]",
        ),
        (
            "duplicate version key",
            "version = \"0.20.0\", features",
            "version = \"0.20.0\", version = \"0.20.0\", features",
        ),
        (
            "duplicate features key",
            "features = [\"digest\"]",
            "features = [\"digest\"], features = [\"digest\"]",
        ),
    ];
    for (label, original, replacement) in invalid_cases {
        let malformed = fixture.replacen(original, replacement, 1);
        assert_ne!(malformed, fixture, "fixture substitution failed: {label}");
        assert!(
            check_document(&malformed, "0.20", "1.100.1").is_err(),
            "fixture should fail: {label}"
        );
    }
}

#[test]
fn test_out_of_fence_declaration_does_not_count() {
    let fixture = version_fixture("0.20", "1.100.1", "0.20.0");
    let outside_fence = fixture.replacen(
        "```toml\nqubit-io = { version = \"0.20.0\", features = [\"futures-io\"] }\n```",
        "qubit-io = { version = \"0.20.0\", features = [\"futures-io\"] }",
        1,
    );
    assert_ne!(outside_fence, fixture, "fixture substitution failed");
    assert!(
        check_document(&outside_fence, "0.20", "1.100.1").is_err(),
        "out-of-fence declaration must not satisfy the install example count"
    );
}
