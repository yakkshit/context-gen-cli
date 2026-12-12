mod bm25;
mod entropy;
mod graph;
mod llm_verifier;
mod scanner;
mod tokenizer;

use bm25::Bm25Index;
use entropy::{compute_top_k_entropy, pack_context_window};
use graph::DependencyGraph;
use llm_verifier::run_tiny_llm_with_verifier;
use scanner::{scan_repository, FileSignature};
use serde::Serialize;
use std::env;
use std::path::PathBuf;
use std::time::Instant;

#[derive(Serialize)]
struct DistillOutput {
    status: String,
    entropy: f64,
    margin_ratio: f64,
    used_tokens: usize,
    budget: usize,
    engine: String,
    intent: String,
    primary_files: Vec<String>,
    blast_radius: Vec<String>,
    hallucinations_blocked: Vec<String>,
    output: String,
}

fn detect_intent(prompt: &str) -> (&'static str, &'static str) {
    let p = prompt.to_lowercase();
    if ["fix", "bug", "error", "crash", "fail", "emfile", "broken", "debug"]
        .iter()
        .any(|k| p.contains(k))
    {
        return (
            "Root-Cause Debugging & Fix",
            "Reproduce the failure path first, check upstream callers in the dependency graph, and avoid band-aid patches.",
        );
    }
    if ["refactor", "clean", "optimize", "speed", "memory", "architecture"]
        .iter()
        .any(|k| p.contains(k))
    {
        return (
            "Refactoring & Optimization",
            "Preserve existing public function signatures and exports so downstream dependents do not break.",
        );
    }
    if ["auth", "security", "token", "env", "secret", "key", "permission"]
        .iter()
        .any(|k| p.contains(k))
    {
        return (
            "Security, Auth & Configuration",
            "Never hardcode secrets; validate inputs at the boundary and check existing auth guards first.",
        );
    }
    (
        "Feature Implementation",
        "Mirror existing patterns in the codebase; keep new logic modular and add unit/integration coverage.",
    )
}

pub fn run_distill(root: PathBuf, prompt: &str, budget: usize) -> DistillOutput {
    let files = scan_repository(&root);
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2);
    let threads = if cores >= 6 && files.len() >= 80 { 2 } else { 1 };

    if files.is_empty() {
        return DistillOutput {
            status: "needs_clarification".to_string(),
            entropy: 1.0,
            margin_ratio: 1.0,
            used_tokens: 0,
            budget,
            engine: format!("Rust Core ({} CPU thread)", threads),
            intent: "Unknown".to_string(),
            primary_files: vec![],
            blast_radius: vec![],
            hallucinations_blocked: vec![],
            output: "No source files detected here. Which directory contains your project code? (e.g., `src/` or `app/`)".to_string(),
        };
    }

    let index = Bm25Index::build(&files);
    let base_scores = index.score_query(prompt);
    let dep_graph = DependencyGraph::build(&files);
    let propagated = dep_graph.propagate_scores(&base_scores);

    let (mut metrics, candidates) = compute_top_k_entropy(&propagated, 8);
    let q_tokens = tokenizer::tokenize_identifiers(prompt);
    let q_len = q_tokens.len();
    let has_generic_verb = q_tokens.iter().any(|t| {
        matches!(t.as_str(), "add" | "fix" | "updat" | "update" | "refactor" | "creat" | "create" | "chang" | "change" | "remov" | "remove" | "improv" | "improve")
    });
    if q_len <= 2 && ((metrics.initial_h_norm >= 0.55 && metrics.margin_ratio < 2.5) || has_generic_verb) {
        metrics.is_ambiguous = true;
    }
    let mut all_sorted: Vec<(usize, f64)> = propagated.iter().copied().enumerate().collect();
    all_sorted.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    let all_sorted_indices: Vec<usize> = all_sorted.into_iter().map(|(i, _)| i).collect();

    let (intent_label, intent_advice) = detect_intent(prompt);
    let candidate_indices: Vec<usize> = candidates.iter().map(|c| c.index).collect();

    // Optional Tiny Local LLM + Deterministic Anti-Hallucination Verifier
    let llm_res = run_tiny_llm_with_verifier(prompt, &candidate_indices, &files, metrics.is_ambiguous, threads);
    let mut hallucinations_blocked = Vec::new();
    let mut engine_desc = format!("Rust BM25+ + AST Graph ({} CPU thread)", threads);

    let final_ambiguous = if let Some(ref llm) = llm_res {
        engine_desc = format!("Rust BM25+ + AST + {} ({} CPU thread)", llm.model_name, threads);
        hallucinations_blocked = llm.hallucinated_stripped.clone();
        llm.action == "clarify" || metrics.is_ambiguous
    } else {
        metrics.is_ambiguous
    };

    if final_ambiguous {
        let top_paths: Vec<String> = candidates.iter().take(3).map(|c| files[c.index].path.clone()).collect();
        let questions = if let Some(ref llm) = llm_res {
            if !llm.questions.is_empty() {
                llm.questions
                    .iter()
                    .enumerate()
                    .map(|(i, q)| format!("{}. {}", i + 1, q))
                    .collect::<Vec<_>>()
            } else {
                vec![
                    format!("1. **Target Module:** Which file should I focus on? (e.g., `{}`)", top_paths.join("`, `")),
                    "2. **Expected Behavior:** Should this modify existing signatures or add a new helper?".to_string(),
                ]
            }
        } else {
            vec![
                format!("1. **Target Module:** Which file should I focus on? (e.g., `{}`)", top_paths.join("`, `")),
                format!("2. **Implementation Pattern:** Should I extend `{}` or create a standalone module?", top_paths.first().cloned().unwrap_or_else(|| "src/index.js".to_string())),
            ]
        };

        let output = format!(
            "CLARIFICATION NEEDED (Before Writing Code):\nI detected **{}** (Normalized Entropy H = {:.2}, Margin = {:.2}x), and the target scope is ambiguous. Please clarify:\n\n{}",
            intent_label,
            metrics.initial_h_norm,
            metrics.margin_ratio,
            questions.join("\n")
        );

        return DistillOutput {
            status: "needs_clarification".to_string(),
            entropy: (metrics.initial_h_norm * 100.0).round() / 100.0,
            margin_ratio: (metrics.margin_ratio * 100.0).round() / 100.0,
            used_tokens: 0,
            budget,
            engine: engine_desc,
            intent: intent_label.to_string(),
            primary_files: top_paths,
            blast_radius: vec![],
            hallucinations_blocked,
            output,
        };
    }

    let (packed, used_tokens) = pack_context_window(&candidates, &all_sorted_indices, &files, budget);
    let picked_indices: Vec<usize> = packed.iter().map(|p| p.index).collect();
    let primary_files: Vec<String> = picked_indices.iter().map(|&i| files[i].path.clone()).collect();
    let blast_radius = dep_graph.blast_radius(&picked_indices, &files);

    let refs: String = packed
        .iter()
        .map(|p| {
            if p.tier == "signature" {
                format!("  • {}", p.snippet)
            } else {
                format!("  • {} [{} | ~{} tok]\n```text\n{}\n```", files[p.index].path, p.tier, p.tokens, p.snippet)
            }
        })
        .collect::<Vec<_>>()
        .join("\n");

    let mut lines = vec![
        format!("### Senior Engineer Context Plan ({} / {} tokens | {})", used_tokens, budget, engine_desc),
        format!("- **Task:** {}", prompt),
        format!("- **Engineering Mode:** {}", intent_label),
        format!("- **Entropy:** H_norm = {:.2} (Margin {:.2}x)", metrics.initial_h_norm, metrics.margin_ratio),
        "- **Primary Files to Reference:**".to_string(),
        refs,
    ];

    if !blast_radius.is_empty() {
        lines.push(format!(
            "- **Blast Radius (Check for breaking changes):** {}",
            blast_radius.iter().take(6).cloned().collect::<Vec<_>>().join(", ")
        ));
    }

    let final_advice = llm_res
        .as_ref()
        .filter(|l| !l.synthesis.trim().is_empty())
        .map(|l| l.synthesis.as_str())
        .unwrap_or(intent_advice);
    lines.push(format!("- **Architecture Guardrail:** {}", final_advice));

    DistillOutput {
        status: "ready".to_string(),
        entropy: (metrics.final_h_norm * 100.0).round() / 100.0,
        margin_ratio: (metrics.margin_ratio * 100.0).round() / 100.0,
        used_tokens,
        budget,
        engine: engine_desc,
        intent: intent_label.to_string(),
        primary_files,
        blast_radius,
        hallucinations_blocked,
        output: lines.join("\n"),
    }
}

fn run_stress_test(num_queries: usize, num_files: usize) {
    let start = Instant::now();
    let mut synthetic_files = Vec::with_capacity(num_files);
    let domains = ["auth", "watcher", "scanner", "graph", "database", "router", "billing", "cache", "cli", "parser"];
    let langs = ["ts", "js", "python", "rust", "java", "dart", "go"];

    for i in 0..num_files {
        let dom = domains[i % domains.len()];
        let lang = langs[i % langs.len()];
        synthetic_files.push(FileSignature {
            path: format!("src/{}/module_{}_{}.{}", dom, dom, i, lang),
            workspace: if i % 3 == 0 { "python".to_string() } else { "root".to_string() },
            language: lang.to_string(),
            role: "lib".to_string(),
            imports: vec![format!("./module_{}_{}", domains[(i + 1) % domains.len()], (i + 1) % num_files)],
            exports: vec![format!("handle_{}_{}", dom, i), format!("validate_{}", dom)],
            symbols: vec![format!("process_{}", dom)],
            doc_signals: vec![format!("Handles {} pipeline and error recovery", dom)],
            preview_snippet: String::new(),
            full_content: format!("export function handle_{}_{}() {{ /* {} */ }}", dom, i, dom),
            tokens_estimate: 24,
            full_tokens: 180,
            hash: format!("{:012x}", i),
        });
    }

    let index = Bm25Index::build(&synthetic_files);
    let dep_graph = DependencyGraph::build(&synthetic_files);
    let queries = [
        "fix auth jwt token validation",
        "stop watcher crashing with emfile",
        "optimize dependency graph parser",
        "database schema migration",
        "xyzunknownquery123",
        "update",
    ];

    let mut nan_count = 0usize;
    let mut clarified_vague = 0usize;
    let mut ready_specific = 0usize;

    for q_idx in 0..num_queries {
        let q = queries[q_idx % queries.len()];
        let scores = index.score_query(q);
        let prop = dep_graph.propagate_scores(&scores);
        let (metrics, _) = compute_top_k_entropy(&prop, 8);
        if metrics.initial_h_norm.is_nan() || metrics.margin_ratio.is_nan() {
            nan_count += 1;
        }
        if q == "xyzunknownquery123" && metrics.is_ambiguous {
            clarified_vague += 1;
        }
        if q == "fix auth jwt token validation" && !metrics.is_ambiguous {
            ready_specific += 1;
        }
    }

    let elapsed = start.elapsed();
    let res = serde_json::json!({
        "queries_evaluated": num_queries,
        "repo_files": num_files,
        "elapsed_ms": elapsed.as_millis(),
        "qps": (num_queries as f64 / elapsed.as_secs_f64().max(0.001)).round(),
        "nan_count": nan_count,
        "vague_queries_caught": clarified_vague,
        "specific_queries_passed": ready_specific,
    });
    println!("{}", serde_json::to_string_pretty(&res).unwrap());
    assert_eq!(nan_count, 0, "Zero NaNs allowed in mathematical stress test!");
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.get(1).map(|s| s.as_str()) == Some("stress-test") {
        let mut queries = 1_000_000usize;
        let mut files = 500usize;
        let mut i = 2;
        while i < args.len() {
            match args[i].as_str() {
                "--queries" => { queries = args.get(i + 1).and_then(|v| v.parse().ok()).unwrap_or(1_000_000); i += 2; }
                "--files" => { files = args.get(i + 1).and_then(|v| v.parse().ok()).unwrap_or(500); i += 2; }
                _ => { i += 1; }
            }
        }
        run_stress_test(queries, files);
        return;
    }

    // Default: distill subcommand or direct flags
    let mut root = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut prompt = String::new();
    let mut budget = 250usize;
    let mut json_mode = false;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "distill" => { i += 1; }
            "--root" | "-r" => { if let Some(v) = args.get(i + 1) { root = PathBuf::from(v); i += 2; } else { i += 1; } }
            "--prompt" | "-q" => { if let Some(v) = args.get(i + 1) { prompt = v.clone(); i += 2; } else { i += 1; } }
            "--budget" | "-b" => { budget = args.get(i + 1).and_then(|v| v.parse().ok()).unwrap_or(250); i += 2; }
            "--json" => { json_mode = true; i += 1; }
            other if !other.starts_with('-') && prompt.is_empty() => { prompt = other.to_string(); i += 1; }
            _ => { i += 1; }
        }
    }

    if prompt.trim().is_empty() {
        eprintln!("Usage: ctx-core distill --root <dir> --prompt <text> [--budget 250..128000] [--json]");
        std::process::exit(1);
    }

    let out = run_distill(root, &prompt, budget);
    if json_mode {
        println!("{}", serde_json::to_string(&out).unwrap());
    } else {
        println!("{}", out.output);
    }
}
