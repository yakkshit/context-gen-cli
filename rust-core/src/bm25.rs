use crate::scanner::FileSignature;
use crate::tokenizer::{expand_query_tokens, tokenize_identifiers};
use std::collections::HashMap;

pub struct Bm25Index {
    path_tf: Vec<HashMap<String, f64>>,
    sym_tf: Vec<HashMap<String, f64>>,
    body_tf: Vec<HashMap<String, f64>>,
    doc_len: Vec<f64>,
    avg_dl: f64,
    idf: HashMap<String, f64>,
    roles: Vec<String>,
    langs: Vec<String>,
    n_docs: usize,
}

impl Bm25Index {
    /// Builds a field-isolated BM25F index over all scanned files.
    pub fn build(files: &[FileSignature]) -> Self {
        let n_docs = files.len();
        let mut path_tf = Vec::with_capacity(n_docs);
        let mut sym_tf = Vec::with_capacity(n_docs);
        let mut body_tf = Vec::with_capacity(n_docs);
        let mut doc_len = Vec::with_capacity(n_docs);
        let mut df: HashMap<String, usize> = HashMap::new();
        let mut roles = Vec::with_capacity(n_docs);
        let mut langs = Vec::with_capacity(n_docs);

        for f in files {
            roles.push(f.role.clone());
            langs.push(f.language.clone());
            let mut p_map: HashMap<String, f64> = HashMap::new();
            let mut s_map: HashMap<String, f64> = HashMap::new();
            let mut b_map: HashMap<String, f64> = HashMap::new();
            let mut seen_in_doc = std::collections::HashSet::new();

            for t in tokenize_identifiers(&format!("{} {} {}", f.path, f.workspace, f.role)) {
                *p_map.entry(t.clone()).or_insert(0.0) += 1.0;
                seen_in_doc.insert(t);
            }
            for t in tokenize_identifiers(&format!("{} {}", f.exports.join(" "), f.symbols.join(" "))) {
                *s_map.entry(t.clone()).or_insert(0.0) += 1.0;
                seen_in_doc.insert(t);
            }
            let body_slice: String = f.full_content.chars().take(4000).collect();
            for t in tokenize_identifiers(&format!("{} {} {}", f.imports.join(" "), f.doc_signals.join(" "), body_slice)) {
                *b_map.entry(t.clone()).or_insert(0.0) += 1.0;
                seen_in_doc.insert(t);
            }

            let len: f64 = b_map.values().sum::<f64>() + s_map.values().sum::<f64>() + p_map.values().sum::<f64>();
            doc_len.push(len.max(1.0));
            path_tf.push(p_map);
            sym_tf.push(s_map);
            body_tf.push(b_map);

            for term in seen_in_doc {
                *df.entry(term).or_insert(0) += 1;
            }
        }

        let avg_dl = if n_docs > 0 {
            doc_len.iter().sum::<f64>() / n_docs as f64
        } else {
            1.0
        };

        let mut idf = HashMap::new();
        for (term, freq) in df {
            let n = n_docs as f64;
            let df_val = freq as f64;
            let val = ((n - df_val + 0.5) / (df_val + 0.5) + 1.0).ln().max(0.1);
            idf.insert(term, val);
        }

        Self { path_tf, sym_tf, body_tf, doc_len, avg_dl, idf, roles, langs, n_docs }
    }

    /// Scores all documents against a natural-language or code query using field-isolated BM25F.
    pub fn score_query(&self, query: &str) -> Vec<f64> {
        let base_tokens = tokenize_identifiers(query);
        let q_tokens = expand_query_tokens(&base_tokens);
        let k1 = 1.2;
        let b = 0.75;

        let mut scores = vec![0.0; self.n_docs];
        if q_tokens.is_empty() || self.n_docs == 0 {
            return scores;
        }

        let base_set: std::collections::HashSet<&String> = base_tokens.iter().collect();
        let wants_test = base_tokens.iter().any(|t| matches!(t.as_str(), "test" | "spec" | "benchmark" | "fixture"));
        let wants_config = base_tokens.iter().any(|t| matches!(t.as_str(), "pom" | "maven" | "package" | "config" | "depend" | "dependencies" | "version" | "pyproject" | "pubspec" | "cargo"));

        for i in 0..self.n_docs {
            let dl = self.doc_len[i];
            let norm = 1.0 - b + b * (dl / self.avg_dl);
            let mut s = 0.0;
            let mut base_hits = 0usize;

            for qt in &q_tokens {
                let idf = self.idf.get(qt).copied().unwrap_or(0.5);
                let is_base = base_set.contains(qt);
                let q_w = if is_base { 1.0 } else { 0.35 };

                let p_tf = self.path_tf[i].get(qt).copied().unwrap_or(0.0);
                let s_tf = self.sym_tf[i].get(qt).copied().unwrap_or(0.0);
                let b_tf = self.body_tf[i].get(qt).copied().unwrap_or(0.0);

                if is_base && (p_tf > 0.0 || s_tf > 0.0 || b_tf > 0.0) {
                    base_hits += 1;
                }

                // Independent saturation per field (BM25F): path hits cannot be drowned out by body repetition
                let p_score = if p_tf > 0.0 { 3.2 * (p_tf * (k1 + 1.0)) / (p_tf + k1) } else { 0.0 };
                let s_score = if s_tf > 0.0 { 2.2 * (s_tf * (k1 + 1.0)) / (s_tf + k1) } else { 0.0 };
                let b_score = if b_tf > 0.0 { 0.9 * (b_tf * (k1 + 1.0)) / (b_tf + k1 * norm) } else { 0.0 };

                s += q_w * idf * (p_score + s_score + b_score);
            }

            if !base_set.is_empty() && s > 0.0 {
                let coverage = (base_hits as f64 / base_set.len() as f64).min(1.0);
                s *= 0.50 + 0.70 * coverage * coverage;
            }
            if self.roles[i] == "test" && !wants_test {
                s *= 0.45;
            } else if self.langs[i] == "config" && !wants_config {
                s *= 0.55;
            }
            scores[i] = s;
        }

        scores
    }
}
