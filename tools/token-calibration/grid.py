"""网格搜索字符权重：整体偏差 <= +8%（保守方向），同时压低低估样本与 p05 低估。

先按语料内容缓存真实 token 数，重复运行不再打 /tokenize。

跑法：python tools/token-calibration/grid.py
"""

import io
import itertools
import json
import sqlite3
import urllib.request
from pathlib import Path


def repo_root() -> Path:
    """往上找 Cargo.toml：脚本放哪儿都能找到仓库根。"""
    for parent in Path(__file__).resolve().parents:
        if (parent / "Cargo.toml").exists():
            return parent
    raise SystemExit("找不到仓库根（没有 Cargo.toml）")


ROOT = repo_root()
ENDPOINT = "http://127.0.0.1:8080/tokenize"
CACHE = Path(__file__).resolve().parent / "tokens_cache.json"


def classify(ch):
    o = ord(ch)
    if (
        0x4E00 <= o <= 0x9FFF
        or 0x3400 <= o <= 0x4DBF
        or 0x3000 <= o <= 0x303F
        or 0xFF00 <= o <= 0xFFEF
    ):
        return "cjk"
    if ch.isspace():
        return "ascii"
    if ch.isascii() and ch.isalpha():
        return "ascii"
    if ch.isascii() and ch.isdigit():
        return "digit"
    if ch.isascii() and not ch.isalnum():
        return "symbol"
    return "cjk"


def counts(text, keys):
    c = dict.fromkeys(keys, 0)
    for ch in text:
        k = classify(ch)
        if k in c:
            c[k] += 1
    return c


def tokenize(text):
    body = json.dumps({"content": text, "add_special": False}).encode("utf-8")
    req = urllib.request.Request(
        ENDPOINT, data=body, headers={"Content-Type": "application/json"}
    )
    with urllib.request.urlopen(req, timeout=30) as r:
        return len(json.load(r).get("tokens", []))


def collect():
    out = []
    db = ROOT / "data" / "global" / "zhuo-global.db"
    conn = sqlite3.connect(db)
    for (s,) in conn.execute("select summary from memories where confirmed = 1 order by id"):
        out.append(s)
    for (t, c) in conn.execute("select title, content from lore_entries order by id"):
        out.append(f"{t}\n{c}")
    conn.close()
    vault = ROOT / "data" / "vault"
    for p in sorted(vault.rglob("*.md")):
        if p.name.startswith("."):
            continue
        text = p.read_text(encoding="utf-8", errors="ignore")
        out.append(f"{p.relative_to(vault)}\n{text[:1500]}")
    return [t.strip() for t in out if t.strip()]


def real_tokens(corpus):
    cache = {}
    if CACHE.exists():
        cache = json.loads(CACHE.read_text(encoding="utf-8"))
    out = []
    for t in corpus:
        if t in cache:
            out.append((t, cache[t]))
            continue
        n = tokenize(t)
        cache[t] = n
        out.append((t, n))
    CACHE.write_text(json.dumps(cache, ensure_ascii=False), encoding="utf-8")
    return out


def stats(rows, w, keys):
    total_real = 0
    total_est = 0
    devs = []
    for text, real, c in rows:
        est = sum(w[keys.index(k)] * v for k, v in c.items())
        total_real += real
        total_est += est
        devs.append(est / real - 1)
    devs.sort()
    return {
        "overall": total_est / total_real - 1,
        "p05": devs[int(len(devs) * 0.05)],
        "p50": devs[len(devs) // 2],
        "p95": devs[int(len(devs) * 0.95)],
        "under": sum(1 for d in devs if d < 0),
        "n": len(devs),
    }


corpus = collect()
rows_raw = real_tokens(corpus)
keys = ["cjk", "ascii", "digit", "symbol"]
rows = [(t, r, counts(t, keys)) for t, r in rows_raw]
print(f"样本 {len(rows)} 条", file=io.StringIO())

best = []
for cjk, ascii, digit, symbol in itertools.product(
    [0.70, 0.75, 0.80, 0.85, 0.90],
    [0.20, 0.25, 0.30, 0.35],
    [0.90, 1.00, 1.10],
    [0.55, 0.65, 0.75, 0.85],
):
    w = [cjk, ascii, digit, symbol]
    s = stats(rows, w, keys)
    if s["overall"] > 0.08 or s["overall"] < -0.02:
        continue
    best.append((s["under"], s["p05"], s["overall"], s["p50"], s["p95"], w, s))

best.sort(key=lambda x: (x[0], x[1]))
for under, p05, overall, p50, p95, w, s in best[:15]:
    print(
        f"cjk={w[0]} ascii={w[1]} digit={w[2]} sym={w[3]} | 整体 {overall:+.1%} "
        f"p05 {p05:+.1%} p50 {p50:+.1%} p95 {p95:+.1%} 低估 {under}/{s['n']}"
    )
