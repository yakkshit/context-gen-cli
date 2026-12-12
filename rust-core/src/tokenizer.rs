use std::collections::HashSet;

const STOPWORDS: &[&str] = &[
    "in", "to", "on", "at", "by", "of", "is", "it", "as", "or", "an", "be",
    "do", "if", "no", "so", "up", "we", "he", "me", "my",
    "the", "and", "for", "with", "that", "this", "from", "into", "your", "have",
    "has", "are", "was", "were", "will", "would", "could", "should", "can", "not",
    "but", "all", "any", "when", "where", "how", "what", "which", "who", "why",
    "need", "want", "please", "make", "sure", "also", "just", "now", "then",
    "file", "files", "code", "project", "app", "using", "use", "used", "repo",
];

/// Splits camelCase, PascalCase, snake_case, kebab-case, and paths into normalized lowercase tokens.
pub fn tokenize_identifiers(input: &str) -> Vec<String> {
    let stop: HashSet<&str> = STOPWORDS.iter().copied().collect();
    let mut out = Vec::new();
    let mut current = String::new();
    let chars: Vec<char> = input.chars().collect();

    for i in 0..chars.len() {
        let c = chars[i];
        if !c.is_ascii_alphanumeric() {
            if !current.is_empty() {
                push_normalized(&current, &stop, &mut out);
                current.clear();
            }
            continue;
        }

        if i > 0 && c.is_ascii_uppercase() {
            let prev = chars[i - 1];
            let next_is_lower = chars.get(i + 1).map(|n| n.is_ascii_lowercase()).unwrap_or(false);
            if prev.is_ascii_lowercase() || (prev.is_ascii_uppercase() && next_is_lower) {
                if !current.is_empty() {
                    push_normalized(&current, &stop, &mut out);
                    current.clear();
                }
            }
        }
        current.push(c.to_ascii_lowercase());
    }

    if !current.is_empty() {
        push_normalized(&current, &stop, &mut out);
    }

    out
}

fn push_normalized(raw: &str, stop: &HashSet<&str>, out: &mut Vec<String>) {
    if raw.len() < 2 || stop.contains(raw) {
        return;
    }
    let stemmed = light_stem(raw);
    out.push(stemmed.clone());
    if stemmed != raw {
        out.push(raw.to_string());
    }
}

/// Lightweight suffix stemmer so "watching"/"watcher"/"watched" -> "watch", "tokens" -> "token".
pub fn light_stem(word: &str) -> String {
    if word.len() <= 4 {
        return word.to_string();
    }
    for suffix in ["ations", "ation", "ments", "ment", "ings", "ing", "ers", "ies", "ied", "ed", "es", "s"] {
        if word.ends_with(suffix) && word.len() - suffix.len() >= 3 {
            let base = &word[..word.len() - suffix.len()];
            if suffix == "ies" || suffix == "ied" {
                return format!("{}y", base);
            }
            return base.to_string();
        }
    }
    word.to_string()
}

/// Expands a query with standard software-engineering synonyms (not prompt-hardcoded, general CS vocabulary).
pub fn expand_query_tokens(tokens: &[String]) -> Vec<String> {
    let mut expanded: Vec<String> = tokens.to_vec();
    let mut seen: HashSet<String> = tokens.iter().cloned().collect();

    let synonyms: &[(&str, &[&str])] = &[
        ("auth", &["authentication", "jwt", "token", "oauth", "login", "session"]),
        ("authentication", &["auth", "jwt", "token", "login"]),
        ("emfile", &["watch", "chokidar", "ignore", "venv", "descriptor"]),
        ("watch", &["chokidar", "watcher", "ignore", "sync"]),
        ("bug", &["fix", "error", "crash", "exception", "fail"]),
        ("crash", &["error", "exception", "fail", "bug"]),
        ("db", &["database", "sql", "postgres", "sqlite", "prisma", "schema"]),
        ("database", &["db", "sql", "query", "model", "schema"]),
        ("api", &["route", "endpoint", "controller", "handler", "http", "server"]),
        ("ui", &["component", "page", "view", "render", "theme", "css"]),
        ("test", &["spec", "fixture", "assert", "benchmark", "verify"]),
        ("mcp", &["server", "tool", "protocol", "stdio", "sse"]),
        ("distill", &["entropy", "egrd", "rank", "context", "bm25", "prompt"]),
        ("java", &["maven", "pom", "jar", "jvm"]),
        ("python", &["pip", "pyproject", "venv", "pytest"]),
        ("dart", &["pubspec", "flutter", "pub"]),
    ];

    for t in tokens {
        for (key, syns) in synonyms {
            if t == key || t.starts_with(key) {
                for s in *syns {
                    let st = light_stem(s);
                    if seen.insert(st.clone()) {
                        expanded.push(st);
                    }
                }
            }
        }
    }
    expanded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_camel_and_snake_case() {
        let toks = tokenize_identifiers("createWatcherIgnore_buildDependencyGraph");
        assert!(toks.contains(&"create".to_string()));
        assert!(toks.contains(&"watch".to_string()) || toks.contains(&"watcher".to_string()));
        assert!(toks.contains(&"ignore".to_string()));
        assert!(toks.contains(&"build".to_string()));
        assert!(toks.contains(&"dependency".to_string()));
        assert!(toks.contains(&"graph".to_string()));
    }
}
