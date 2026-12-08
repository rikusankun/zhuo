"""细网格搜索：整体偏差 <= +8%，压低低估样本数与最坏低估幅度。

缓存沿用 tokens_cache.json。
"""

import io
import itertools
import json
from pathlib import Path

import grid  # 复用 collect / real_tokens / classify

KEYS = ["cjk", "ascii", "digit", "symbol"]


def stats(rows, w):
    total_real = 0
    total_est = 0
    devs = []
    for text, real, c in rows:
        est = sum(w[KEYS.index(k)] * v for k, v in c.items())
        total_real += real
        total_est += est
        devs.append(est / real - 1)
    devs.sort()
    return {
        "overall": total_est / total_real - 1,
        "p05": devs[int(len(devs) * 0.05)],
        "p50": devs[len(devs) // 2],
        "p95": devs[int(len(devs) * 0.95)],
        "worst": devs[0],
        "under": sum(1 for d in devs if d < 0),
        "n": len(devs),
    }


corpus = grid.collect()
rows = [
    (t, r, grid.counts(t, KEYS)) for t, r in grid.real_tokens(corpus)
]

best = []
for cjk, ascii_, digit, symbol in itertools.product(
    [0.75, 0.775, 0.80, 0.825, 0.85, 0.875, 0.90, 0.925, 0.95],
    [0.15, 0.175, 0.20, 0.225, 0.25, 0.275, 0.30, 0.325, 0.35],
    [0.85, 0.90, 0.95, 1.00, 1.05, 1.10, 1.15],
    [0.60, 0.65, 0.70, 0.75, 0.80, 0.85, 0.90],
):
    w = [cjk, ascii_, digit, symbol]
    s = stats(rows, w)
    if s["overall"] > 0.08 or s["overall"] < -0.02:
        continue
    best.append((s["under"], s["worst"], s["p05"], s["overall"], s["p50"], s["p95"], w, s))

best.sort(key=lambda x: (x[0], x[1], x[2]))
for under, worst, p05, overall, p50, p95, w, s in best[:20]:
    print(
        f"cjk={w[0]:.3f} ascii={w[1]:.3f} digit={w[2]:.2f} sym={w[3]:.2f} | "
        f"整体 {overall:+.1%} p05 {p05:+.1%} p50 {p50:+.1%} p95 {p95:+.1%} "
        f"最坏 {worst:+.1%} 低估 {under}/{s['n']}"
    )

print("\n--- 当前选定 ---")
w = [0.85, 0.20, 0.90, 0.75]
s = stats(rows, w)
print(json.dumps(s, ensure_ascii=False, indent=2))
