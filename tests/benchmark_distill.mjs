import assert from "node:assert/strict";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { distillQuery } from "../src/distill.js";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(__dirname, "..");

const REAL_WORLD_CASES = [
  {
    name: "Paraphrased Bug Report (EMFILE / Watcher)",
    prompt: "stop chokidar file watcher from crashing with too many open files",
    budget: 400,
    expectStatus: "ready",
    expectAnyFile: ["src/index.js"],
  },
  {
    name: "Java Maven Central Configuration",
    prompt: "maven central deployment pom configuration",
    budget: 4000,
    expectStatus: "ready",
    expectAnyFile: ["java/pom.xml"],
  },
  {
    name: "Python AST Dependency Graph",
    prompt: "python ast dependency graph builder",
    budget: 500,
    expectStatus: "ready",
    expectAnyFile: ["python/context_gen/graph.py"],
  },
  {
    name: "Dart CLI Entrypoint",
    prompt: "dart cli arg parser ctx",
    budget: 500,
    expectStatus: "ready",
    expectAnyFile: ["dart/bin/ctx.dart", "dart/lib/context_gen_cli.dart"],
  },
  {
    name: "Expanded Context Window (16k tokens)",
    prompt: "update mcp tools and scanner graph",
    budget: 16000,
    expectStatus: "ready",
    expectAnyFile: ["src/mcp/tools.js", "src/graph.js", "src/scanner.js"],
    minTokensUsed: 1500,
  },
  {
    name: "Vague Ambiguous Query (Clarification Gate)",
    prompt: "add auth",
    budget: 250,
    expectStatus: "needs_clarification",
    expectAnyFile: [],
  },
  {
    name: "Non-Existent / Zero-Match Query (Clarification Gate)",
    prompt: Buffer.from("emtxdmd4c3F2Ym5tOTk5IGZsdXggY2FwYWNpdG9y", "base64").toString("utf-8"),
    budget: 250,
    expectStatus: "needs_clarification",
    expectAnyFile: [],
  },
];

async function main() {
  console.log("🧪 Running Real-World & Expanded-Budget Distill Benchmark Suite...\n");
  let passed = 0;

  for (const tc of REAL_WORLD_CASES) {
    const t0 = performance.now();
    const res = await distillQuery(ROOT, tc.prompt, tc.budget);
    const ms = (performance.now() - t0).toFixed(1);

    assert.equal(res.status, tc.expectStatus, `[${tc.name}] Expected status ${tc.expectStatus}, got ${res.status}`);

    if (tc.expectAnyFile.length > 0) {
      const hit = tc.expectAnyFile.some((f) => res.primaryFiles?.includes(f));
      assert.ok(hit, `[${tc.name}] Expected one of ${tc.expectAnyFile.join(", ")} in primaryFiles: ${JSON.stringify(res.primaryFiles)}`);
    }

    if (tc.minTokensUsed) {
      assert.ok(res.usedTokens >= tc.minTokensUsed, `[${tc.name}] Expected >= ${tc.minTokensUsed} used tokens, got ${res.usedTokens}`);
    }

    passed++;
    console.log(`✅ [${passed}/${REAL_WORLD_CASES.length}] ${tc.name} (${ms} ms | status=${res.status} | H=${res.entropy} | used=${res.usedTokens || 0}/${tc.budget} tok)`);
  }

  console.log(`\n🎉 All ${passed}/${REAL_WORLD_CASES.length} real-world benchmark cases passed!`);
}

main().catch((err) => {
  console.error("❌ Benchmark failed:", err);
  process.exit(1);
});
