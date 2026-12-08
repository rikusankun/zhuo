"""在「整体偏差 ∈ (-2%, +8%]」的硬约束内，p95 最优能压到多少。

背景：定稿系数（cjk 0.85 / ascii 0.20 / digit 0.90 / symbol 0.75）的
p95 是 +34.8%，远超 8%。这个脚本回答两个问题：

1. 8% 容差到底卡的是哪个统计量 —— 卡的是**整体偏差**（见 grid2.py 的硬约束）。
2. p95 能不能也压进 8% —— 在整体约束内**不可行**：p95 最优只能到 +11.6%，
   而那组系数把低估样本从 28 推到 89、最坏低估从 -26.8% 推到 -38.6%，
   硬顶被顶穿的风险反而变大。

跑法（需要本地 llama.cpp 的 POST /tokenize 在跑）：
    python tools/token-calibration/p95_probe.py
"""

import contextlib
import io
import itertools
import json
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

# grid.py 在 import 时就会跑一遍自己的搜索并打印结果；这里只想借它的取样/打分函数，
# 把它的输出吞掉，免得跟本脚本的结果混在一起。
with contextlib.redirect_stdout(io.StringIO()):
    import grid

try:
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
except Exception:
    pass

KEYS = ["cjk", "ascii", "digit", "symbol"]


def stats(rows, w):
    """与 grid2.stats 同一套算式（这里复制一份，避免 import grid2 触发它的搜索）。"""
    total_real = 0
    total_est = 0
    devs = []
    for _text, real, c in rows:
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
rows = [(t, r, grid.counts(t, KEYS)) for t, r in grid.real_tokens(corpus)]

feasible = []
for cjk, ascii_, digit, symbol in itertools.product(
    [0.70 + 0.025 * i for i in range(13)],  # 0.70 .. 1.00
    [0.15 + 0.025 * i for i in range(9)],  # 0.15 .. 0.35
    [0.80 + 0.05 * i for i in range(9)],  # 0.80 .. 1.20
    [0.55 + 0.05 * i for i in range(9)],  # 0.55 .. 0.95
):
    w = [cjk, ascii_, digit, symbol]
    s = stats(rows, w)
    if s["overall"] > 0.08 or s["overall"] < -0.02:
        continue
    feasible.append((s["p95"], s["p50"], s["overall"], s["worst"], s["under"], w, s))

feasible.sort(key=lambda x: x[0])
print(f"满足整体约束（-2%..+8%）的系数组合：{len(feasible)} 组\n")
print("--- p95 最小的 5 组 ---")
for p95, p50, overall, worst, under, w, s in feasible[:5]:
    print(
        f"cjk={w[0]:.3f} ascii={w[1]:.3f} digit={w[2]:.2f} sym={w[3]:.2f} | "
        f"p95 {p95:+.1%} p50 {p50:+.1%} 整体 {overall:+.1%} "
        f"最坏 {worst:+.1%} 低估 {under}/{s['n']}"
    )

print("\n--- 当前选定 ---")
w = [0.85, 0.20, 0.90, 0.75]
print(json.dumps(stats(rows, w), ensure_ascii=False, indent=2))

best_p95 = feasible[0][0] if feasible else None
print("\n--- p95 ≤ 8% 是否可行（在整体约束内）---")
if best_p95 is None:
    print("没有可行组合")
else:
    print(f"最小可达 p95 = {best_p95:+.1%} -> " + ("可行" if best_p95 <= 0.08 else "不可行"))
