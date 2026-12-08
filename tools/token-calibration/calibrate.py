"""用本地 llama.cpp /tokenize 校准 token 估算系数。

跑法：python tools/token-calibration/calibrate.py
"""
import json
import os
import sqlite3
import sys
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


def classify(ch):
    o = ord(ch)
    # CJK 统一表意文字 + 扩展 + 中文标点 + 全角
    if (
        0x4E00 <= o <= 0x9FFF
        or 0x3400 <= o <= 0x4DBF
        or 0x3000 <= o <= 0x303F
        or 0xFF00 <= o <= 0xFFEF
    ):
        return "cjk"
    if ch.isascii() and ch.isalpha():
        return "ascii"
    if ch.isspace():
        return "ascii"
    if ch.isascii() and (ch.isdigit() or not ch.isalnum()):
        return "symbol"
    return "cjk"


def counts(text):
    c = {"cjk": 0, "ascii": 0, "symbol": 0}
    for ch in text:
        c[classify(ch)] += 1
    return c


def tokenize(text):
    body = json.dumps({"content": text, "add_special": False}).encode("utf-8")
    req = urllib.request.Request(
        ENDPOINT, data=body, headers={"Content-Type": "application/json"}
    )
    with urllib.request.urlopen(req, timeout=30) as r:
        return len(json.load(r).get("tokens", []))


def collect_corpus():
    out = []
    db = ROOT / "data" / "global" / "zhuo-global.db"
    if db.exists():
        conn = sqlite3.connect(db)
        for (s,) in conn.execute(
            "select summary from memories where confirmed = 1 order by id"
        ):
            out.append(("memory", s))
        for (t, c) in conn.execute(
            "select title, content from lore_entries order by id"
        ):
            out.append((f"lore:{t}", c))
        conn.close()
    vault = ROOT / "data" / "vault"
    if vault.is_dir():
        for p in sorted(vault.rglob("*.md")):
            if p.name.startswith("."):
                continue
            text = p.read_text(encoding="utf-8", errors="ignore")
            out.append((f"vault:{p.relative_to(vault)}", text[:1200]))
    return out


def solve3(a, b):
    """解 3x3 正规方程。"""
    n = 3
    ata = [[sum(a[i][r] * a[i][c] for i in range(len(a))) for c in range(n)] for r in range(n)]
    atb = [sum(a[i][r] * b[i] for i in range(len(a))) for r in range(n)]
    # 高斯消元
    m = [row[:] + [atb[i]] for i, row in enumerate(ata)]
    for i in range(n):
        p = max(range(i, n), key=lambda r: abs(m[r][i]))
        m[i], m[p] = m[p], m[i]
        if abs(m[i][i]) < 1e-12:
            continue
        for r in range(n):
            if r == i:
                continue
            f = m[r][i] / m[i][i]
            for c in range(i, n + 1):
                m[r][c] -= f * m[i][c]
    return [m[i][n] / m[i][i] if abs(m[i][i]) > 1e-12 else 0.0 for i in range(n)]


SPEC = {"cjk": 1.0, "ascii": 0.28, "symbol": 0.5}


def main():
    corpus = collect_corpus()
    if not corpus:
        print("没有语料")
        return 1
    rows = []
    total_spec = 0
    total_real = 0
    total_chars = 0
    per_class_chars = {"cjk": 0, "ascii": 0, "symbol": 0}
    a = []
    b = []
    for name, text in corpus:
        text = text.strip()
        if not text:
            continue
        try:
            real = tokenize(text)
        except Exception as e:  # noqa: BLE001
            print(f"tokenize 失败 {name}: {e}")
            continue
        c = counts(text)
        spec = sum(SPEC[k] * v for k, v in c.items())
        total_spec += spec
        total_real += real
        total_chars += sum(c.values())
        for k in per_class_chars:
            per_class_chars[k] += c[k]
        a.append([c["cjk"], c["ascii"], c["symbol"]])
        b.append(float(real))
        rows.append((name, real, spec, sum(c.values()), c))
    print(f"样本 {len(rows)} 条，字符 {total_chars}，真实 token {total_real}")
    print(
        "整体偏差(spec/real-1): {:.1%}  每字符真实 token {:.4f}".format(
            total_spec / total_real - 1, total_real / total_chars
        )
    )
    w = solve3(a, b)
    print("拟合系数 cjk={:.4f} ascii={:.4f} symbol={:.4f}".format(*w))
    # 拟合后的整体偏差与逐条偏差分布
    fit_spec = sum(w[0] * r[4]["cjk"] + w[1] * r[4]["ascii"] + w[2] * r[4]["symbol"] for r in rows)
    print("拟合后整体偏差: {:.1%}".format(fit_spec / total_real - 1))
    devs = []
    for name, real, spec, n, c in rows:
        fit = w[0] * c["cjk"] + w[1] * c["ascii"] + w[2] * c["symbol"]
        devs.append((fit / real - 1, name, real, fit))
    devs.sort()
    print("逐条偏差 p05={:.1%} p50={:.1%} p95={:.1%} max={:.1%}".format(
        devs[int(len(devs) * 0.05)][0], devs[len(devs) // 2][0],
        devs[int(len(devs) * 0.95)][0], devs[-1][0]))
    over = [d for d in devs if d[0] < 0]
    print("拟合后低估（估算 < 真实）的样本: {}/{}".format(len(over), len(devs)))
    for d in devs[:5]:
        print("  低估 {:.1%} {} real={} fit={:.1f}".format(*d))
    # 每类字符占比
    print("字符占比:", {k: round(v / total_chars, 3) for k, v in per_class_chars.items()})
    return 0


if __name__ == "__main__":
    sys.exit(main())
