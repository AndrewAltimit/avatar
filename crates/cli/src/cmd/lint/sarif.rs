//! `avatar lint --format sarif`: the report as SARIF 2.1.0, in the subset GitHub code scanning reads
//! (<https://docs.github.com/en/code-security/code-scanning/integrating-with-code-scanning/sarif-support-for-code-scanning>).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use avatar_lint::{LintReport, RULES, Severity};
use serde_json::{Value, json};

/// Where a finding about the project as a whole is shown; code scanning wants a file for each.
const PROJECT_FILE: &str = "Packages/vpm-manifest.json";

fn level(severity: Severity) -> &'static str {
    match severity {
        Severity::Error => "error",
        Severity::Warn => "warning",
        Severity::Info => "note",
    }
}

/// `input` is the path given to `avatar lint`. File locations come out relative to the current
/// directory, normally the repository root, when the project is below it.
pub fn render(report: &LintReport, input: &Path) -> Result<Value> {
    let here = std::env::current_dir().context("finding the current directory")?;
    // Findings inside a package have no file of their own in the repository.
    let package = input.is_file().then(|| from_here(input, &here));
    let root = from_here(Path::new(&report.project_root), &here);

    let results: Vec<Value> = report
        .diagnostics
        .iter()
        .map(|d| {
            let mut text = d.message.clone();
            let uri = match (&package, &d.file) {
                (Some(package), Some(file)) => {
                    text = format!("{file}: {text}");
                    package.clone()
                }
                (Some(package), None) => package.clone(),
                (None, file) => root.join(file.as_deref().unwrap_or(PROJECT_FILE)),
            };
            if let Some(hint) = &d.hint {
                text = format!("{text}\n{hint}");
            }
            json!({
                "ruleId": d.code,
                "ruleIndex": RULES.iter().position(|r| r.code == d.code),
                "level": level(d.severity),
                "message": { "text": text },
                "locations": [{
                    "physicalLocation": {
                        "artifactLocation": { "uri": uri_of(&uri) },
                        // Findings are about whole assets, but a region is required.
                        "region": { "startLine": 1 },
                    },
                }],
            })
        })
        .collect();
    let rules: Vec<Value> = RULES
        .iter()
        .map(|r| {
            json!({
                "id": r.code,
                "shortDescription": { "text": r.summary },
                "defaultConfiguration": { "level": level(r.severity) },
            })
        })
        .collect();
    Ok(json!({
        "$schema": "https://json.schemastore.org/sarif-2.1.0.json",
        "version": "2.1.0",
        "runs": [{
            "tool": { "driver": {
                "name": "avatar-lint",
                "version": env!("CARGO_PKG_VERSION"),
                "rules": rules,
            }},
            "results": results,
        }],
    }))
}

/// `path` relative to `here`, or absolute if it isn't below it.
fn from_here(path: &Path, here: &Path) -> PathBuf {
    // The report's root is canonical, so compare like with like; Windows adds a `\\?\` prefix.
    let canonical = |p: &Path| {
        let p = p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
        match p.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
            Some(plain) => PathBuf::from(plain),
            None => p,
        }
    };
    let path = canonical(path);
    match path.strip_prefix(canonical(here)) {
        Ok(relative) => relative.to_path_buf(),
        Err(_) => path,
    }
}

/// A path as a URI reference: `/` separators, everything but unreserved characters escaped.
fn uri_of(path: &Path) -> String {
    let text = path.to_string_lossy();
    let text = if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text.into_owned()
    };
    let mut out = match path.is_absolute() {
        true if text.starts_with('/') => "file://".to_string(),
        true => "file:///".to_string(),
        false => String::new(),
    };
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                out.push(byte as char);
            }
            // The drive letter's colon.
            b':' if path.is_absolute() => out.push(':'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_become_uris() {
        let uri = |p: &str| uri_of(Path::new(p));
        assert_eq!(
            uri("My Project/Assets/ミク#1.mat"),
            "My%20Project/Assets/%E3%83%9F%E3%82%AF%231.mat"
        );
        let (absolute, expected) = if cfg!(windows) {
            (r"C:\a b\x.mat", "file:///C:/a%20b/x.mat")
        } else {
            ("/a b/x.mat", "file:///a%20b/x.mat")
        };
        assert_eq!(uri(absolute), expected);
    }
}
