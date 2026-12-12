import json
import math
import os
import re
import shutil
import subprocess
from pathlib import Path

IGNORE_DIRS = {
    "node_modules", ".git", ".next", "dist", "build", ".graviton",
    "target", "__pycache__", ".venv", "venv", ".dart_tool", "bin", "obj",
    "test", "tests", "context", "public", "site-packages",
}

SUPPORTED_EXT = {
    ".ts": "ts", ".tsx": "ts", ".js": "js", ".jsx": "js",
    ".py": "python", ".rs": "rust", ".go": "go", ".dart": "dart",
    ".java": "java", ".cs": "csharp",
}


def _find_rust_core_binary() -> str | None:
    exe = "ctx-core.exe" if os.name == "nt" else "ctx-core"
    here = Path(__file__).resolve()
    candidates = [
        here.parents[2] / "rust-core" / "target" / "release" / exe,
        Path.cwd() / "rust-core" / "target" / "release" / exe,
    ]
    for c in candidates:
        if c.exists() and os.access(c, os.X_OK):
            return str(c)
    return shutil.which("ctx-core")


def get_hardware_budget(file_count: int) -> dict:
    total_cores = os.cpu_count() or 2
    allocated = 2 if (total_cores >= 6 and file_count >= 80) else 1
    return {"total_cores": total_cores, "allocated_threads": allocated}


def _tokenize_identifiers(text: str) -> list[str]:
    spaced = re.sub(r"([a-z])([A-Z])", r"\1 \2", text)
    return [t for t in re.split(r"[^a-z0-9]+", spaced.lower()) if len(t) >= 2]


def scan_signatures(root_dir: Path) -> list[dict]:
    sigs = []
    for dirpath, dirnames, filenames in os.walk(root_dir):
        dirnames[:] = [
            d for d in dirnames
            if d not in IGNORE_DIRS and "venv" not in d.lower() and not d.startswith(".") and not d.endswith(".egg-info")
        ]
        for fname in filenames:
            ext = Path(fname).suffix
            if ext not in SUPPORTED_EXT and fname not in {"pom.xml", "package.json", "pyproject.toml", "Cargo.toml"}:
                continue
            full_path = Path(dirpath) / fname
            rel_path = str(full_path.relative_to(root_dir))
            try:
                code = full_path.read_text(encoding="utf-8", errors="ignore")
            except Exception:
                continue

            imports = re.findall(r"(?:import|from|use|using)\s+['\"]?([\w./:-]+)", code)[:8]
            exports = re.findall(r"(?:export\s+(?:async\s+)?(?:function|const|class)|def|class|pub\s+fn|func)\s+([A-Za-z_]\w*)", code)[:8]
            tokens = max(10, len(f"{rel_path} {' '.join(imports)} {' '.join(exports)}") // 4)
            sigs.append({
                "path": rel_path,
                "lang": SUPPORTED_EXT.get(ext, "config"),
                "imports": list(dict.fromkeys(imports)),
                "exports": list(dict.fromkeys(exports)),
                "tokens": tokens,
            })
    return sigs


def distill_query(root_dir: str, prompt: str, budget: int = 250) -> dict:
    root = Path(root_dir).resolve()
    rust_bin = _find_rust_core_binary()
    if rust_bin:
        try:
            proc = subprocess.run(
                [rust_bin, "distill", "--root", str(root), "--prompt", prompt, "--budget", str(budget), "--json"],
                capture_output=True,
                text=True,
                timeout=25,
                check=True,
            )
            parsed = json.loads(proc.stdout)
            return {
                "status": "needs_clarification" if parsed.get("status") == "needs_clarification" else "ready",
                "entropy": parsed.get("entropy", 0.0),
                "margin_ratio": parsed.get("margin_ratio", 1.0),
                "used_tokens": parsed.get("used_tokens", 0),
                "primary_files": parsed.get("primary_files", []),
                "output": parsed.get("output", ""),
            }
        except Exception:
            pass

    sigs = scan_signatures(root)
    hw = get_hardware_budget(len(sigs))
    if not sigs:
        return {"status": "needs_clarification", "output": "No source files found. Which directory contains your code?"}

    words = _tokenize_identifiers(prompt)
    scored = []
    for s in sigs:
        p_toks = set(_tokenize_identifiers(s["path"]))
        s_toks = set(_tokenize_identifiers(" ".join(s["imports"] + s["exports"])))
        sc = 0.0
        for w in words:
            if w in p_toks:
                sc += 3.0
            elif w in s_toks:
                sc += 2.0
        scored.append((s, sc))

    scored.sort(key=lambda x: x[1], reverse=True)
    top_k = scored[: min(8, len(scored))]
    top_score = top_k[0][1]

    if top_score <= 1e-9:
        sample = top_k[0][0]["path"]
        return {
            "status": "needs_clarification",
            "entropy": 1.0,
            "output": f"CLARIFICATION NEEDED:\n1. **Target Module:** Which file should I focus on? (e.g., `{sample}`)",
        }

    temp = max(0.15, top_score * 0.25)
    exps = [math.exp((sc - top_score) / temp) for _, sc in top_k]
    total_exp = sum(exps) or 1e-12
    probs = [e / total_exp for e in exps]
    raw_h = -sum(p * math.log2(p) for p in probs if p > 1e-9)
    h_norm = raw_h / math.log2(len(top_k)) if len(top_k) > 1 else 0.0
    margin = (probs[0] / probs[1]) if (len(probs) > 1 and probs[1] > 1e-9) else 99.0

    if h_norm >= 0.86 and margin < 1.30:
        sample = top_k[0][0]["path"]
        return {
            "status": "needs_clarification",
            "entropy": round(h_norm, 2),
            "output": f"CLARIFICATION NEEDED (H_norm={h_norm:.2f}):\n1. **Target Module:** Extend `{sample}` or create a new module?",
        }

    picked = []
    used_tokens = 0
    for sig, _ in top_k:
        if used_tokens + sig["tokens"] > budget and picked:
            break
        picked.append(sig)
        used_tokens += sig["tokens"]

    refs = "\n".join(
        f"  • {p['path']} [{p['lang']}] — exports: [{', '.join(p['exports'][:4])}], imports: [{', '.join(p['imports'][:4])}]"
        for p in picked
    )
    output = (
        f"### Senior Engineer Context Plan ({used_tokens} / {budget} tokens | CPU: {hw['allocated_threads']} core)\n"
        f"- **Task:** {prompt}\n"
        f"- **Primary Files to Reference:**\n{refs}\n"
        f"- **Architecture Guardrail:** Match existing imports, function signatures, and module boundaries."
    )
    return {"status": "ready", "entropy": round(h_norm, 2), "output": output}
