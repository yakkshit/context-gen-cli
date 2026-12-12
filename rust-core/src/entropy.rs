use crate::scanner::FileSignature;

#[derive(Debug, Clone)]
pub struct EntropyMetrics {
    pub initial_h_norm: f64,
    pub final_h_norm: f64,
    pub margin_ratio: f64,
    pub top_score: f64,
    pub is_ambiguous: bool,
}

#[derive(Debug, Clone)]
pub struct RankedCandidate {
    pub index: usize,
    pub score: f64,
    pub prob: f64,
    pub delta_h: f64,
    pub info_per_token: f64,
}

/// Computes scale-invariant Top-K normalized Shannon Entropy in [0.0, 1.0].
/// Fixes the N-file collapse where softmax over 50+ files forced entropy >= 1.5 bits.
pub fn compute_top_k_entropy(scores: &[f64], k: usize) -> (EntropyMetrics, Vec<RankedCandidate>) {
    let n = scores.len();
    if n == 0 {
        return (
            EntropyMetrics {
                initial_h_norm: 1.0,
                final_h_norm: 1.0,
                margin_ratio: 1.0,
                top_score: 0.0,
                is_ambiguous: true,
            },
            Vec::new(),
        );
    }

    let mut indexed: Vec<(usize, f64)> = scores.iter().copied().enumerate().collect();
    indexed.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

    let k_eff = k.min(n).max(1);
    let top_k = &indexed[..k_eff];
    let top_score = top_k[0].1;

    // If nothing in the entire repo matched at all (top_score == 0), it is maximally ambiguous
    if top_score <= 1e-9 {
        return (
            EntropyMetrics {
                initial_h_norm: 1.0,
                final_h_norm: 1.0,
                margin_ratio: 1.0,
                top_score: 0.0,
                is_ambiguous: true,
            },
            top_k
                .iter()
                .map(|&(idx, sc)| RankedCandidate {
                    index: idx,
                    score: sc,
                    prob: 1.0 / k_eff as f64,
                    delta_h: 0.0,
                    info_per_token: 0.0,
                })
                .collect(),
        );
    }

    if k_eff == 1 {
        return (
            EntropyMetrics {
                initial_h_norm: 0.0,
                final_h_norm: 0.0,
                margin_ratio: 99.0,
                top_score,
                is_ambiguous: false,
            },
            vec![RankedCandidate {
                index: top_k[0].0,
                score: top_score,
                prob: 1.0,
                delta_h: 1.0,
                info_per_token: 1.0,
            }],
        );
    }

    // Calibrated softmax over Top-K relative to top_score (scale-invariant!)
    let temperature = (top_score * 0.25).max(0.15);
    let exps: Vec<f64> = top_k.iter().map(|&(_, s)| ((s - top_score) / temperature).exp()).collect();
    let exp_sum: f64 = exps.iter().sum::<f64>().max(1e-12);
    let probs: Vec<f64> = exps.iter().map(|e| e / exp_sum).collect();

    let mut raw_h = 0.0;
    for &p in &probs {
        if p > 1e-9 {
            raw_h -= p * p.log2();
        }
    }
    let max_h = (k_eff as f64).log2().max(1e-9);
    let h_norm = (raw_h / max_h).clamp(0.0, 1.0);

    let margin_ratio = if probs.len() > 1 && probs[1] > 1e-9 {
        probs[0] / probs[1]
    } else {
        99.0
    };

    // Multi-file cluster check: if top 1-4 files clearly dominate the tail (5..K), it's a multi-file task, not ambiguity
    let cluster_drop = if probs.len() >= 5 && probs[4] > 1e-9 {
        probs[0] / probs[4]
    } else {
        99.0
    };

    // Ambiguous only if normalized entropy is high AND neither top-1 nor top-cluster separates from the tail
    let is_ambiguous = h_norm >= 0.86 && margin_ratio < 1.30 && cluster_drop < 1.65;

    let candidates = top_k
        .iter()
        .enumerate()
        .map(|(rank, &(idx, sc))| RankedCandidate {
            index: idx,
            score: sc,
            prob: probs[rank],
            delta_h: probs[rank] * h_norm,
            info_per_token: probs[rank],
        })
        .collect();

    (
        EntropyMetrics {
            initial_h_norm: h_norm,
            final_h_norm: (h_norm * (1.0 - probs[0])).clamp(0.0, 1.0),
            margin_ratio,
            top_score,
            is_ambiguous,
        },
        candidates,
    )
}

#[derive(Debug, Clone)]
pub struct PackedContextItem {
    pub index: usize,
    pub tier: &'static str,
    pub tokens: usize,
    pub snippet: String,
}

/// Adaptive Context Window Packer:
/// Supports budgets from 250 tokens up to 128,000+ tokens seamlessly.
pub fn pack_context_window(
    candidates: &[RankedCandidate],
    all_sorted_indices: &[usize],
    files: &[FileSignature],
    budget: usize,
) -> (Vec<PackedContextItem>, usize) {
    let mut packed = Vec::new();
    let mut used = 0;

    // Tier 1: Compact signatures for top candidates
    for c in candidates {
        let f = &files[c.index];
        if used + f.tokens_estimate > budget && !packed.is_empty() {
            break;
        }
        let sig_line = format!(
            "{} [{}/{}] — exports: [{}], imports: [{}]",
            f.path,
            f.language,
            f.role,
            f.exports.iter().take(6).cloned().collect::<Vec<_>>().join(", "),
            f.imports.iter().take(6).cloned().collect::<Vec<_>>().join(", ")
        );
        used += f.tokens_estimate;
        packed.push(PackedContextItem {
            index: c.index,
            tier: "signature",
            tokens: f.tokens_estimate,
            snippet: sig_line,
        });
    }

    // Tier 2: Expand to AST preview snippets when budget > 500
    if budget > 500 {
        for item in &mut packed {
            let f = &files[item.index];
            let preview_tok = (f.preview_snippet.len() / 4).max(20);
            if used + preview_tok <= budget {
                item.tier = "preview";
                item.tokens += preview_tok;
                item.snippet = format!("{}\n{}", item.snippet, f.preview_snippet);
                used += preview_tok;
            }
        }
    }

    // Tier 3: Expand to full source code when budget > 3500 (up to 128k+ tokens!)
    if budget > 3500 {
        for &idx in all_sorted_indices.iter().take(32) {
            let f = &files[idx];
            let extra_tok = f.full_tokens;
            if used + extra_tok <= budget {
                if let Some(existing) = packed.iter_mut().find(|p| p.index == idx) {
                    used = used.saturating_sub(existing.tokens);
                    existing.tier = "full_source";
                    existing.tokens = extra_tok;
                    existing.snippet = f.full_content.clone();
                    used += extra_tok;
                } else {
                    used += extra_tok;
                    packed.push(PackedContextItem {
                        index: idx,
                        tier: "full_source",
                        tokens: extra_tok,
                        snippet: f.full_content.clone(),
                    });
                }
            }
        }
    }

    (packed, used)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_invariant_entropy_does_not_collapse_on_large_repo() {
        let mut scores = vec![0.05; 5000];
        scores[42] = 9.5; // Clear winner among 5,000 files
        scores[43] = 2.0;

        let (metrics, _) = compute_top_k_entropy(&scores, 8);
        assert!(!metrics.is_ambiguous, "Clear winner in 5000-file repo must NOT trigger ambiguity");
        assert!(metrics.initial_h_norm < 0.5);
        assert!(metrics.margin_ratio > 2.0);
    }

    #[test]
    fn zero_match_or_flat_tie_triggers_clarification() {
        let scores = vec![0.0; 100];
        let (metrics, _) = compute_top_k_entropy(&scores, 8);
        assert!(metrics.is_ambiguous);
        assert_eq!(metrics.initial_h_norm, 1.0);
    }
}
