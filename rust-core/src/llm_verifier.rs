use crate::scanner::FileSignature;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmVerificationResult {
    pub used_llm: bool,
    pub model_name: String,
    pub action: String, // "plan" | "clarify"
    pub verified_files: Vec<String>,
    pub hallucinated_stripped: Vec<String>,
    pub synthesis: String,
    pub questions: Vec<String>,
}

#[derive(Deserialize)]
struct OllamaTagsResponse {
    models: Option<Vec<OllamaModelInfo>>,
}

#[derive(Deserialize)]
struct OllamaModelInfo {
    name: String,
}

#[derive(Deserialize)]
struct OllamaGenerateResponse {
    response: Option<String>,
}

#[derive(Deserialize)]
struct TinyLlmJson {
    action: Option<String>,
    referenced_files: Option<Vec<String>>,
    referenced_symbols: Option<Vec<String>>,
    questions: Option<Vec<String>>,
    plan: Option<String>,
}

/// Detects a tiny local LLM via Ollama on 127.0.0.1:11434 (0ms fail-fast if not running).
pub fn detect_local_tiny_llm() -> Option<String> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_millis(120))
        .timeout_read(Duration::from_millis(400))
        .build();

    let resp = agent.get("http://127.0.0.1:11434/api/tags").call().ok()?;
    let parsed: OllamaTagsResponse = resp.into_json().ok()?;
    let models = parsed.models?;

    // Prefer fast tiny coding/instruct models first
    let preferred = [
        "qwen2.5-coder:0.5b",
        "qwen2.5:0.5b",
        "smollm2",
        "qwen2.5-coder:1.5b",
        "llama3.2:1b",
    ];
    for pref in preferred {
        if let Some(m) = models.iter().find(|m| m.name.starts_with(pref)) {
            return Some(m.name.clone());
        }
    }
    models.first().map(|m| m.name.clone())
}

/// Calls the tiny LLM with strict closed-world context + JSON grammar + AST hallucination verifier.
pub fn run_tiny_llm_with_verifier(
    prompt: &str,
    candidate_indices: &[usize],
    files: &[FileSignature],
    is_retrieval_ambiguous: bool,
    threads: usize,
) -> Option<LlmVerificationResult> {
    let model = detect_local_tiny_llm()?;

    let valid_paths: HashSet<String> = files.iter().map(|f| f.path.clone()).collect();
    let valid_symbols: HashSet<String> = files
        .iter()
        .flat_map(|f| f.exports.iter().chain(f.symbols.iter()).cloned())
        .collect();

    let context_block: String = candidate_indices
        .iter()
        .take(6)
        .map(|&idx| {
            let f = &files[idx];
            format!(
                "- {} [{}] exports:[{}] symbols:[{}]",
                f.path,
                f.language,
                f.exports.iter().take(5).cloned().collect::<Vec<_>>().join(", "),
                f.symbols.iter().take(5).cloned().collect::<Vec<_>>().join(", ")
            )
        })
        .collect::<Vec<_>>()
        .join("\n");

    let system_prompt = if is_retrieval_ambiguous {
        format!(
            "You are a strict Senior Engineer assistant. The user's request is ambiguous across the files below. \
Ask 2 concise, concrete clarifying questions referencing ONLY these exact file paths. Never invent file paths. \
Output strict JSON: {{\"action\":\"clarify\",\"referenced_files\":[],\"referenced_symbols\":[],\"questions\":[\"...\"],\"plan\":\"\"}}\n\nAVAILABLE FILES:\n{}",
            context_block
        )
    } else {
        format!(
            "You are a strict Senior Engineer assistant. Give a concise 1-2 sentence implementation/debugging guardrail referencing ONLY the files and symbols below. \
Never invent file paths or symbols. Output strict JSON: {{\"action\":\"plan\",\"referenced_files\":[\"...\"],\"referenced_symbols\":[\"...\"],\"questions\":[],\"plan\":\"...\"}}\n\nAVAILABLE FILES:\n{}",
            context_block
        )
    };

    let full_prompt = format!("{}\n\nUSER PROMPT: {}\nIS_RETRIEVAL_AMBIGUOUS: {}\nJSON:", system_prompt, prompt, is_retrieval_ambiguous);

    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_millis(300))
        .timeout_read(Duration::from_secs(12))
        .build();

    let body = serde_json::json!({
        "model": model,
        "prompt": full_prompt,
        "format": "json",
        "stream": false,
        "options": {
            "temperature": 0.1,
            "num_thread": threads.min(2),
            "num_predict": 220
        }
    });

    let resp = agent
        .post("http://127.0.0.1:11434/api/generate")
        .send_json(body)
        .ok()?;
    let gen: OllamaGenerateResponse = resp.into_json().ok()?;
    let raw_json = gen.response?;
    let parsed: TinyLlmJson = serde_json::from_str(&raw_json).ok()?;

    // DETERMINISTIC ANTI-HALLUCINATION AST VERIFIER
    let mut verified_files = Vec::new();
    let mut hallucinated_stripped = Vec::new();

    for f in parsed.referenced_files.unwrap_or_default() {
        if valid_paths.contains(&f) {
            verified_files.push(f);
        } else {
            hallucinated_stripped.push(f);
        }
    }
    for s in parsed.referenced_symbols.unwrap_or_default() {
        if !valid_symbols.contains(&s) {
            hallucinated_stripped.push(format!("symbol:{}", s));
        }
    }

    // Hard Kill-Switch: retrieval ambiguity always forces clarify; if the LLM hallucinated paths/symbols, strip them and fall back cleanly
    let action = if is_retrieval_ambiguous {
        "clarify".to_string()
    } else {
        "plan".to_string()
    };
    let safe_synthesis = if hallucinated_stripped.is_empty() {
        parsed.plan.unwrap_or_default()
    } else {
        String::new() // Reject hallucinated synthesis so deterministic AST guardrail is used instead
    };

    Some(LlmVerificationResult {
        used_llm: true,
        model_name: model,
        action,
        verified_files,
        hallucinated_stripped,
        synthesis: safe_synthesis,
        questions: parsed.questions.unwrap_or_default(),
    })
}

/// Optional cached semantic vector store (.graviton/vectors.json) keyed by file SHA-256.
#[derive(Serialize, Deserialize, Default)]
pub struct VectorCache {
    pub vectors: HashMap<String, Vec<f32>>,
}

impl VectorCache {
    pub fn load(root: &Path) -> Self {
        let p = root.join(".graviton").join("vectors.json");
        if let Ok(data) = fs::read_to_string(p) {
            if let Ok(parsed) = serde_json::from_str(&data) {
                return parsed;
            }
        }
        Self::default()
    }

    pub fn save(&self, root: &Path) {
        let dir = root.join(".graviton");
        let _ = fs::create_dir_all(&dir);
        if let Ok(json) = serde_json::to_string(&self) {
            let _ = fs::write(dir.join("vectors.json"), json);
        }
    }
}
