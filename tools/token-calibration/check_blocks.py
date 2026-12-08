"""量注入块的 token 估算偏差，并把固定语料快照写回仓库。

输入：Rust 侧导出的 `target/injected_blocks.json`
（由 `cargo test -p zhuo-server injection_measure -- --ignored --nocapture` 生成）
输出：
1. 每一块的估算 vs 真实 token，以及整体偏差分布（诊断用，p95 在这里看）；
2. 门禁快照 `crates/zhuo-server/tests/fixtures/injection_blocks.json`
   ——每块只存「四类字符各多少个」+「真实 token 数」，**不存块正文**
   （一半的块来自用户自己的库，正文不进版本库；凭字符计数能精确重算估算值）。

跑法：python tools/token-calibration/check_blocks.py
"""
import json
import sys
import urllib.request
from datetime import datetime
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
ENDPOINT = "http://127.0.0.1:8080/tokenize"
BLOCKS = ROOT / "target" / "injected_blocks.json"
SNAPSHOT = ROOT / "crates" / "zhuo-server" / "tests" / "fixtures" / "injection_blocks.json"
# 固定语料的块数：少了说明真实库那半没量到，别把子集当全量写进快照
EXPECTED_BLOCKS = 60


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
    snapshot_blocks = []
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
        snapshot_blocks.append(
            {
                "id": b["id"],
                "source": b.get("source", "?"),
                "chars": b["chars"],
                "counts": b["counts"],
                "real_tokens": real,
            }
        )

    devs.sort()
    n = len(devs)
    p05 = devs[int(n * 0.05)][0]
    p50 = devs[n // 2][0]
    p95 = devs[min(int(n * 0.95), n - 1)][0]
    under = sum(1 for d in devs if d[0] < 0)
    overall = total_est / total_real - 1 if total_real else 0.0

    print(f"=== 注入块 token 估算偏差（{n} 块）===")
    print(f"  整体（估算/真实-1）：{overall:+.1%}")
    print(f"  p05 {p05:+.1%} / p50 {p50:+.1%} / p95 {p95:+.1%}（p95 是诊断项，不参与门禁）")
    print(f"  最坏低估：{worst[0]:+.1%}（{worst[1]}，真实 {worst[2]}，估 {worst[3]}）")
    print(f"  低估块数：{under}/{n}（门禁要求 0）")
    print(f"  真实 token 合计 {total_real}，估算合计 {total_est}")
    max_real = max(b for _, _, b, _ in devs)
    max_est = max(e for _, _, _, e in devs)
    print(f"  单块最大：真实 {max_real} token，估算 {max_est} token")
    print("\n  偏差最大的 5 块（正数=多估，负数=少估）：")
    for dev, bid, real, est in devs[-5:]:
        print(f"    {bid}: {dev:+.1%}（真实 {real}，估 {est}）")
    for dev, bid, real, est in devs[:5]:
        print(f"    {bid}: {dev:+.1%}（真实 {real}，估 {est}）")

    # 快照：门禁读它。只存字符计数与真 token 数，不存正文。
    if n != EXPECTED_BLOCKS:
        print(
            f"\n  快照未更新：这次量到 {n} 块，固定语料是 {EXPECTED_BLOCKS} 块"
            "（真实库那半没量到，别把子集当全量写进快照）"
        )
        return 0
    snapshot = {
        "generated_at": datetime.now().strftime("%Y-%m-%d %H:%M"),
        "endpoint": ENDPOINT,
        "note": (
            "注入块固定语料的门禁快照：每块存四类字符的数量与真实 token 数，"
            "不存正文（正文是用户自己的数据）；凭计数表可精确重算估算值。"
        ),
        "blocks": snapshot_blocks,
    }
    SNAPSHOT.parent.mkdir(parents=True, exist_ok=True)
    SNAPSHOT.write_text(
        json.dumps(snapshot, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    print(f"\n  快照已更新：{SNAPSHOT.relative_to(ROOT)}（{n} 块）")
    return 0


if __name__ == "__main__":
    sys.exit(main())
