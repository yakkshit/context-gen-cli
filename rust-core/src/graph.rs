use crate::scanner::FileSignature;
use std::collections::{HashMap, HashSet};

pub struct DependencyGraph {
    /// outgoing[i] = indices of files that file i imports
    pub outgoing: Vec<Vec<usize>>,
    /// incoming[i] = indices of files that import file i (Blast Radius callers)
    pub incoming: Vec<Vec<usize>>,
}

impl DependencyGraph {
    pub fn build(files: &[FileSignature]) -> Self {
        let n = files.len();
        let mut outgoing = vec![Vec::new(); n];
        let mut incoming = vec![Vec::new(); n];

        let mut stem_to_idx: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, f) in files.iter().enumerate() {
            let p = std::path::Path::new(&f.path);
            if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                stem_to_idx.entry(stem.to_string()).or_default().push(i);
            }
        }

        for (i, f) in files.iter().enumerate() {
            let mut linked = HashSet::new();
            for imp in &f.imports {
                let clean = imp.trim_start_matches("./").trim_start_matches("../");
                let target_stem = std::path::Path::new(clean)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or(clean);

                if let Some(candidates) = stem_to_idx.get(target_stem) {
                    for &j in candidates {
                        if i != j && linked.insert(j) {
                            outgoing[i].push(j);
                            incoming[j].push(i);
                        }
                    }
                }
            }
        }

        Self { outgoing, incoming }
    }

    /// Propagates retrieval scores across AST edges (1-hop forward & reverse).
    pub fn propagate_scores(&self, base_scores: &[f64]) -> Vec<f64> {
        let mut scores = base_scores.to_vec();
        for i in 0..base_scores.len() {
            let s = base_scores[i];
            if s <= 0.0 {
                continue;
            }
            for &tgt in &self.outgoing[i] {
                scores[tgt] += s * 0.22;
            }
            for &src in &self.incoming[i] {
                scores[src] += s * 0.14;
            }
        }
        scores
    }

    pub fn blast_radius(&self, picked_indices: &[usize], files: &[FileSignature]) -> Vec<String> {
        let picked_set: HashSet<usize> = picked_indices.iter().copied().collect();
        let mut callers = Vec::new();
        let mut seen = HashSet::new();

        for &idx in picked_indices {
            for &caller in &self.incoming[idx] {
                if !picked_set.contains(&caller) && seen.insert(caller) {
                    callers.push(files[caller].path.clone());
                }
            }
        }
        callers
    }
}
