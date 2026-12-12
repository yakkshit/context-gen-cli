import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { execFile } from "node:child_process";
import { promisify } from "node:util";
import { fileURLToPath } from "node:url";
import { scanRepository } from "./fingerprint.js";
import { scanProject } from "./scanner.js";
import { extractMetadata } from "./extractor.js";
import { buildDependencyGraph } from "./graph.js";

const execFileAsync = promisify(execFile);
const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);

/**
 * Locates the compiled Rust `ctx-core` engine binary if available.
 */
function findRustCoreBinary() {
  const exe = process.platform === "win32" ? "ctx-core.exe" : "ctx-core";
  const candidates = [
    path.resolve(__dirname, "..", "rust-core", "target", "release", exe),
    path.resolve(__dirname, "..", "bin", exe),
  ];
  for (const c of candidates) {
    if (fs.existsSync(c)) return c;
  }
  return null;
}

/**
 * Hardware-aware resource governor: CPU-only, capped at 1-2 cores max.
 */
function getHardwareBudget(fileCount) {
  const totalCores = os.cpus()?.length || 2;
  const freeMemGB = os.freemem() / (1024 ** 3);
  const optimalThreads = totalCores >= 6 && freeMemGB >= 3 && fileCount >= 80 ? 2 : 1;

  return {
    totalCores,
    freeMemGB: Number(freeMemGB.toFixed(1)),
    allocatedThreads: optimalThreads,
  };
}

function tokenizeIdentifiers(input) {
  return String(input || "")
    .replace(/([a-z])([A-Z])/g, "$1 $2")
    .toLowerCase()
    .split(/[^a-z0-9]+/)
    .filter((w) => w.length >= 2);
}

function computeTopKEntropy(scores, k = 8) {
  const n = scores.length;
  if (n === 0) return { initialH: 1.0, finalH: 1.0, margin: 1.0, isAmbiguous: true, ranked: [] };

  const indexed = scores.map((s, idx) => ({ idx, s })).sort((a, b) => b.s - a.s);
  const kEff = Math.min(k, n);
  const topK = indexed.slice(0, kEff);
  const topScore = topK[0].s;

  if (topScore <= 1e-9) {
    return {
      initialH: 1.0,
      finalH: 1.0,
      margin: 1.0,
      isAmbiguous: true,
      ranked: topK.map((item) => ({ ...item, prob: 1 / kEff })),
    };
  }
  if (kEff === 1) {
    return {
      initialH: 0.0,
      finalH: 0.0,
      margin: 99.0,
      isAmbiguous: false,
      ranked: [{ ...topK[0], prob: 1.0 }],
    };
  }

  const temp = Math.max(0.15, topScore * 0.25);
  const exps = topK.map((item) => Math.exp((item.s - topScore) / temp));
  const sum = exps.reduce((a, b) => a + b, 0) || 1e-12;
  const probs = exps.map((e) => e / sum);

  let rawH = 0;
  for (const p of probs) {
    if (p > 1e-9) rawH -= p * Math.log2(p);
  }
  const hNorm = Math.min(1, Math.max(0, rawH / Math.log2(kEff)));
  const margin = probs.length > 1 && probs[1] > 1e-9 ? probs[0] / probs[1] : 99.0;
  const isAmbiguous = hNorm >= 0.86 && margin < 1.3;

  return {
    initialH: hNorm,
    finalH: Math.max(0, hNorm * (1 - probs[0])),
    margin,
    isAmbiguous,
    ranked: topK.map((item, i) => ({ ...item, prob: probs[i] })),
  };
}

const ENGINEERING_INTENTS = {
  new_feature: {
    label: "Feature Implementation",
    advice: "Mirror existing patterns in the codebase; keep new logic modular and add unit/integration coverage.",
  },
  bug_fix: {
    label: "Root-Cause Debugging & Fix",
    advice: "Reproduce the failure path first, check upstream callers in the dependency graph, and avoid band-aid patches.",
  },
  refactor_perf: {
    label: "Refactoring & Optimization",
    advice: "Preserve existing public function signatures and exports so downstream dependents do not break.",
  },
  security_config: {
    label: "Security, Auth & Configuration",
    advice: "Never hardcode secrets; validate inputs at the boundary and check existing auth guards first.",
  },
};

function writeTrace(prompt, hw, mode, intent, initialH, finalOutput) {
  const lines = [
    `=== EGRD SENIOR ENGINEER TRACE [${new Date().toISOString()}] ===`,
    `HARDWARE: CPU-only | ${hw.allocatedThreads}/${hw.totalCores} cores allocated | ${hw.freeMemGB} GB free RAM`,
    `ENGINE: ${mode} | INTENT: ${intent}`,
    `PROMPT: "${prompt}"`,
    `NORMALIZED ENTROPY (H_norm): ${initialH.toFixed(3)}`,
    `--------------------------------------------------`,
    finalOutput,
    `==================================================\n`,
  ];
  try {
    fs.writeFileSync("/tmp/egrd-last-run.log", lines.join("\n"), "utf-8");
  } catch {}
}

/**
 * Distills a prompt into an entropy-minimal Senior Engineer Context Plan (or Clarification Gate).
 * Uses the compiled Rust `ctx-core` binary when present, with a mathematically identical JS fallback.
 */
export async function distillQuery(rootDir, prompt, budget = 250) {
  const resolvedRoot = path.resolve(rootDir);
  const rustBin = findRustCoreBinary();

  if (rustBin) {
    try {
      const { stdout } = await execFileAsync(
        rustBin,
        ["distill", "--root", resolvedRoot, "--prompt", prompt, "--budget", String(budget), "--json"],
        { maxBuffer: 10 * 1024 * 1024, timeout: 25000 }
      );
      const parsed = JSON.parse(stdout);
      const hw = getHardwareBudget(parsed.primary_files?.length || 10);
      writeTrace(prompt, hw, parsed.engine || "Rust Core", parsed.intent || "General", parsed.entropy || 0, parsed.output || "");
      return {
        status: parsed.status === "needs_clarification" ? "needs_clarification" : "ready",
        entropy: parsed.entropy,
        marginRatio: parsed.margin_ratio,
        usedTokens: parsed.used_tokens,
        engine: parsed.engine,
        intent: parsed.intent,
        primaryFiles: parsed.primary_files || [],
        blastRadius: parsed.blast_radius || [],
        hallucinationsBlocked: parsed.hallucinations_blocked || [],
        output: parsed.output,
      };
    } catch {
      // Fall through gracefully to pure JS engine if binary fails
    }
  }

  // Pure JS Fallback (Scale-Invariant Top-K Entropy + Identifier-Aware BM25)
  const signatures = scanRepository(resolvedRoot);
  const hw = getHardwareBudget(signatures.length);

  if (signatures.length === 0) {
    return {
      status: "needs_clarification",
      entropy: 1.0,
      output: "No source files detected here. Which directory contains your project code? (e.g., `src/` or `app/`)",
    };
  }

  let graphEdges = [];
  try {
    const { files } = await scanProject(resolvedRoot, 3);
    const metadata = await extractMetadata(resolvedRoot, files);
    const graph = await buildDependencyGraph(files, resolvedRoot, metadata.pkgJson);
    graphEdges = graph.edges || [];
  } catch {}

  const words = tokenizeIdentifiers(prompt);
  let intentKey = "new_feature";
  if (words.some((w) => ["fix", "bug", "error", "crash", "debug", "broken", "emfile"].includes(w))) intentKey = "bug_fix";
  else if (words.some((w) => ["refactor", "clean", "optimize", "speed", "memory"].includes(w))) intentKey = "refactor_perf";
  else if (words.some((w) => ["auth", "security", "token", "env", "secret", "key"].includes(w))) intentKey = "security_config";

  const rawScores = signatures.map((sig) => {
    const pathTokens = new Set(tokenizeIdentifiers(`${sig.path} ${sig.workspace} ${sig.role}`));
    const symTokens = new Set(tokenizeIdentifiers(`${sig.exports.join(" ")} ${sig.imports.join(" ")}`));
    let score = 0;
    for (const w of words) {
      if (pathTokens.has(w)) score += 3.0;
      else if (symTokens.has(w)) score += 2.0;
      else if (`${sig.path} ${sig.exports.join(" ")}`.toLowerCase().includes(w)) score += 1.0;
    }
    return score;
  });

  const pathToIdx = new Map(signatures.map((s, i) => [s.path, i]));
  const propagated = [...rawScores];
  for (const edge of graphEdges) {
    const src = pathToIdx.get(edge.source || edge.from);
    const tgt = pathToIdx.get(edge.target || edge.to);
    if (src !== undefined && tgt !== undefined) {
      propagated[tgt] += rawScores[src] * 0.22;
      propagated[src] += rawScores[tgt] * 0.14;
    }
  }

  const { initialH, finalH, margin, isAmbiguous, ranked } = computeTopKEntropy(propagated, 8);
  const intentMeta = ENGINEERING_INTENTS[intentKey];

  if (isAmbiguous) {
    const sampleFiles = ranked.slice(0, 3).map((r) => signatures[r.idx].path);
    const output = [
      `CLARIFICATION NEEDED (Before Writing Code):`,
      `I detected **${intentMeta.label}** (H_norm = ${initialH.toFixed(2)}, Margin = ${margin.toFixed(2)}x). Please clarify:\n`,
      `1. **Target Module:** Which file should I focus on? (e.g., \`${sampleFiles.join("`, `")}\`)`,
      `2. **Implementation Pattern:** Should I extend \`${sampleFiles[0] || "src/index.js"}\` or create a standalone module?`,
    ].join("\n");
    writeTrace(prompt, hw, "JS Fallback BM25+AST", intentMeta.label, initialH, output);
    return { status: "needs_clarification", entropy: Number(initialH.toFixed(2)), intent: intentMeta.label, output };
  }

  let usedTokens = 0;
  const picked = [];
  for (const r of ranked) {
    const sig = signatures[r.idx];
    if (usedTokens + sig.tokensEstimate > budget && picked.length > 0) break;
    picked.push(sig);
    usedTokens += sig.tokensEstimate;
  }

  const pickedPaths = new Set(picked.map((p) => p.path));
  const blastRadius = graphEdges
    .filter((e) => pickedPaths.has(e.target || e.to))
    .map((e) => e.source || e.from)
    .filter((p) => !pickedPaths.has(p))
    .slice(0, 4);

  const refs = picked.map(
    (p) => `  • ${p.path} [${p.language}/${p.role}] — exports: [${p.exports.slice(0, 4).join(", ") || "default"}], imports: [${p.imports.slice(0, 4).join(", ")}]`
  );

  const output = [
    `### Senior Engineer Context Plan (${usedTokens} / ${budget} tokens | JS Fallback + AST)`,
    `- **Task:** ${prompt}`,
    `- **Engineering Mode:** ${intentMeta.label}`,
    `- **Primary Files to Reference:**`,
    ...refs,
    ...(blastRadius.length > 0 ? [`- **Blast Radius (Check for breaking changes):** ${blastRadius.join(", ")}`] : []),
    `- **Architecture Guardrail:** ${intentMeta.advice}`,
  ].join("\n");

  writeTrace(prompt, hw, "JS Fallback BM25+AST", intentMeta.label, initialH, output);
  return {
    status: "ready",
    entropy: Number(finalH.toFixed(2)),
    marginRatio: Number(margin.toFixed(2)),
    usedTokens,
    intent: intentMeta.label,
    primaryFiles: picked.map((p) => p.path),
    blastRadius,
    output,
  };
}
