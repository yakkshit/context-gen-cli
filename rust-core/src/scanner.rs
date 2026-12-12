use ignore::WalkBuilder;
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileSignature {
    pub path: String,
    pub workspace: String,
    pub language: String,
    pub role: String,
    pub imports: Vec<String>,
    pub exports: Vec<String>,
    pub symbols: Vec<String>,
    pub doc_signals: Vec<String>,
    pub preview_snippet: String,
    pub full_content: String,
    pub tokens_estimate: usize,
    pub full_tokens: usize,
    pub hash: String,
}

fn detect_lang(ext: &str, file_name: &str) -> Option<&'static str> {
    match file_name {
        "pom.xml" | "package.json" | "pyproject.toml" | "Cargo.toml" | "pubspec.yaml" => {
            return Some("config");
        }
        _ => {}
    }
    match ext {
        "ts" | "tsx" | "mts" => Some("ts"),
        "js" | "jsx" | "mjs" | "cjs" => Some("js"),
        "py" => Some("python"),
        "rs" => Some("rust"),
        "go" => Some("go"),
        "dart" => Some("dart"),
        "java" | "kt" => Some("java"),
        "cs" => Some("csharp"),
        "cpp" | "cc" | "hpp" | "c" | "h" => Some("cpp"),
        "rb" => Some("ruby"),
        _ => None,
    }
}

fn detect_workspace(rel_path: &str) -> String {
    let parts: Vec<&str> = rel_path.split(['/', '\\']).collect();
    if parts.len() >= 3 && matches!(parts[0], "apps" | "packages" | "services" | "crates") {
        return format!("{}/{}", parts[0], parts[1]);
    }
    if parts.len() >= 2 && matches!(parts[0], "python" | "dart" | "java" | "website" | "rust-core") {
        return parts[0].to_string();
    }
    "root".to_string()
}

fn detect_role(rel_path: &str) -> String {
    let p = rel_path.to_lowercase();
    if p.contains("/pages/") || p.contains("/app/") || p.contains("/screens/") || p.contains("/views/") {
        return "page".to_string();
    }
    if p.contains("/components/") || p.contains("/widgets/") {
        return "component".to_string();
    }
    if p.contains("/api/") || p.contains("/routes/") || p.contains("/controllers/") || p.contains("/mcp/") {
        return "api".to_string();
    }
    if p.contains("/models/") || p.contains("/schemas/") || p.contains("/entities/") {
        return "model".to_string();
    }
    if p.contains("/lib/") || p.contains("/utils/") || p.contains("/services/") || p.contains("scanner") || p.contains("graph") || p.contains("distill") {
        return "lib".to_string();
    }
    if p.contains("test") || p.contains("spec") {
        return "test".to_string();
    }
    "core".to_string()
}

pub fn scan_repository(root: &Path) -> Vec<FileSignature> {
    let mut results = Vec::new();
    let ignore_dirs: HashSet<&str> = [
        "node_modules", ".git", ".next", "dist", "build", ".graviton", "target",
        "__pycache__", ".venv", "venv", ".dart_tool", "bin", "obj", "context",
        "public", "site-packages", ".turbo", ".cache", ".pytest_cache",
    ]
    .into_iter()
    .collect();

    let re_import = Regex::new(r#"(?m)^(?:import|from|use|using)\s+['"]?([\w./:@-]+)"#).unwrap();
    let re_export = Regex::new(r#"(?m)(?:export\s+(?:async\s+)?(?:function|const|class|let)|pub\s+(?:async\s+)?(?:fn|struct|enum|trait)|public\s+(?:static\s+|final\s+)?(?:class|interface|record|enum)|(?:async\s+)?def|class|func)\s+([A-Za-z_]\w*)"#).unwrap();
    let re_symbol = Regex::new(r#"(?m)(?:function|fn|def|class|struct|interface|enum)\s+([A-Za-z_]\w*)"#).unwrap();
    let re_comment = Regex::new(r#"(?m)(?://|#|/\*\*?)\s*([^\n]{8,120})"#).unwrap();

    let walker = WalkBuilder::new(root)
        .hidden(false)
        .git_ignore(true)
        .filter_entry(move |entry| {
            let name = entry.file_name().to_string_lossy();
            if entry.depth() > 0 && entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                if ignore_dirs.contains(name.as_ref())
                    || name.to_lowercase().contains("venv")
                    || name.starts_with('.')
                    || name.ends_with(".egg-info")
                {
                    return false;
                }
            }
            true
        })
        .build();

    for entry in walker.flatten() {
        if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
            continue;
        }
        let path = entry.path();
        let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let Some(lang) = detect_lang(ext, file_name) else {
            continue;
        };

        let Ok(code) = fs::read_to_string(path) else {
            continue;
        };
        if code.len() > 350_000 {
            continue; // skip generated/minified bundles
        }

        let rel_path = path
            .strip_prefix(root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");

        let mut hasher = Sha256::new();
        hasher.update(code.as_bytes());
        let hash = format!("{:x}", hasher.finalize())[..12].to_string();

        let mut imports = Vec::new();
        for cap in re_import.captures_iter(&code).take(16) {
            let v = cap[1].to_string();
            if !imports.contains(&v) {
                imports.push(v);
            }
        }

        let mut exports = Vec::new();
        for cap in re_export.captures_iter(&code).take(16) {
            let v = cap[1].to_string();
            if !v.starts_with('_') && !exports.contains(&v) {
                exports.push(v);
            }
        }

        let mut symbols = Vec::new();
        for cap in re_symbol.captures_iter(&code).take(24) {
            let v = cap[1].to_string();
            if !symbols.contains(&v) {
                symbols.push(v);
            }
        }

        let mut doc_signals = Vec::new();
        for cap in re_comment.captures_iter(&code).take(12) {
            doc_signals.push(cap[1].trim().to_string());
        }

        let preview_lines: Vec<&str> = code.lines().take(30).collect();
        let preview_snippet = preview_lines.join("\n");

        let sig_summary = format!("{} {} {}", rel_path, imports.join(" "), exports.join(" "));
        let tokens_estimate = (sig_summary.len() / 4).max(10);
        let full_tokens = (code.len() / 4).max(tokens_estimate);

        results.push(FileSignature {
            path: rel_path.clone(),
            workspace: detect_workspace(&rel_path),
            language: lang.to_string(),
            role: detect_role(&rel_path),
            imports,
            exports,
            symbols,
            doc_signals,
            preview_snippet,
            full_content: code,
            tokens_estimate,
            full_tokens,
            hash,
        });
    }

    results
}
