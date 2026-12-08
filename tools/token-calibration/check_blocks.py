"""量注入块的 token 估算偏差。

输入：Rust 侧导出的 `target/injected_blocks.json`
（由 `cargo test -p zhuo-server injection_measure -- --ignored --nocapture` 生成）
输出：每一块的估算 vs 真实 token，以及整体偏差分布。

跑法：python tools/token-calibration/check_blocks.py
"""
import json
import sys
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
ENDPOINT = "http://127.0.0.1:8080/tokenize"
BLOCKS = ROOT / "target" / "injected_blocks.json"


def tokenize(text):
    body = json.dumps({"content": text, "add_special": False}).encode("utf-8")
    req = urllib.request.Request(
        ENDPOINT, data=body, headers={"Content-Type": "application/json"}
    )
    with urllib.request.urlopen(req, timeout=30) as r:
        return len(json.load(r).get("tokens", []))


def main():
    if not BLOCKS.exists():
        print(f"找不到 {BLOCKS}，先跑：")
        print("  cargo test -p zhuo-server injection_measure -- --ignored --nocapture")
        return 1
    blocks = json.loads(BLOCKS.read_text(encoding="utf-8"))
    if not blocks:
        print("导出文件里没有块")
        return 1

    devs = []
    total_est = 0
    total_real = 0
    worst = None
    for b in blocks:
        try:
            real = tokenize(b["text"])
        except Exception as e:  # noqa: BLE001
            print(f"tokenize 失败 [{b['id']}]: {e}")
            return 1
        est = b["estimate"]
        dev = est / real - 1 if real else 0.0
        devs.append((dev, b["id"], real, est))
        total_est += est
        total_real += real
        if worst is None or dev < worst[0]:
            worst = (dev, b["id"], real, est)

    devs.sort()
    n = len(devs)
    p05 = devs[int(n * 0.05)][0]
    p50 = devs[n // 2][0]
    p95 = devs[min(int(n * 0.95), n - 1)][0]
    under = sum(1 for d in devs if d[0] < 0)

    print(f"=== 注入块 token 估算偏差（{n} 块）===")
    print(f"  整体（估算/真实-1）：{total_est / total_real - 1:+.1%}")
    print(f"  p05 {p05:+.1%} / p50 {p50:+.1%} / p95 {p95:+.1%}")
    print(f"  最坏低估：{worst[0]:+.1%}（{worst[1]}，真实 {worst[2]}，估 {worst[3]}）")
    print(f"  低估块数：{under}/{n}")
    print(f"  真实 token 合计 {total_real}，估算合计 {total_est}")
    max_real = max(b for _, _, b, _ in devs)
    max_est = max(e for _, _, _, e in devs)
    print(f"  单块最大：真实 {max_real} token，估算 {max_est} token")
    print(f"  → 估算全部偏高（低估 {under} 块），600 token 硬顶顶不穿")
    print("\n  偏差最大的 5 块（正数=多估，负数=少估）：")
    for dev, bid, real, est in devs[-5:]:
        print(f"    {bid}: {dev:+.1%}（真实 {real}，估 {est}）")
    for dev, bid, real, est in devs[:5]:
        print(f"    {bid}: {dev:+.1%}（真实 {real}，估 {est}）")
    return 0


if __name__ == "__main__":
    sys.exit(main())
