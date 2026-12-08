# Token 系数校准

`crates/zhuo-memory/src/tokens.rs` 里那组系数（中文 0.85 / ASCII 0.20 / 数字 0.90 /
符号 0.75）就是这么定出来的，脚本在这儿，改系数时可以复跑。

## 前置

- 本机跑着 llama.cpp 的 HTTP 服务，提供 `POST /tokenize`
  （脚本里的 `ENDPOINT`，默认 `http://127.0.0.1:8080/tokenize`）
- 仓库里有真实语料：`data/global/zhuo-global.db`（记忆 + 世界书条目）
  和 `data/vault/**/*.md`（正文）

## 五个脚本

| 脚本 | 干什么 |
|---|---|
| `calibrate.py` | 三类字符（中文 / ASCII / 符号）最小二乘拟合，外加「任务书给的系数偏多少」 |
| `grid.py` | 四类字符的粗网格搜索，约束是整体偏差 ≤ +8% |
| `grid2.py` | 在 `grid.py` 基础上细网格搜索，同时压低「低估样本数」和「最坏低估幅度」——**定稿系数出自这里** |
| `p95_probe.py` | 回答「p95 能不能也压进 8%」：在同一条整体约束内搜 p95 的最小可达值 |
| `check_blocks.py` | 量**实际注入块**的估算偏差（读 `target/injected_blocks.json`） |

`grid.py` 会把每条语料的真实 token 数缓存到同目录的 `tokens_cache.json`，
重复跑不再打 `/tokenize`。缓存是本地派生数据，不进版本库。

## 跑法

```bash
python tools/token-calibration/calibrate.py
python tools/token-calibration/grid.py
python tools/token-calibration/grid2.py
python tools/token-calibration/p95_probe.py
```

`grid2.py` 末尾会打印「当前选定」那组系数的完整统计（整体偏差 / p05 / p50 / p95 /
最坏低估 / 低估样本数），和 `tokens.rs` 注释里写的数字对得上。

## 8% 容差卡的是哪个统计量

卡的是**整体偏差**（`grid2.py` 里的硬约束 `overall ∈ (-2%, +8%]`），
不是逐条分位数。`p95_probe.py` 的结论（2026-12-08）：

```
满足整体约束（-2%..+8%）的系数组合：2961 组
最小可达 p95 = +11.6% -> 不可行
```

p95 在这条约束内**最低只能到 +11.6%**，8% 够不着；而且要拿到这 +11.6%，
中位会从 +9.0% 掉到 −2.9%、低估样本从 28 涨到 89、最坏低估从 −26.8% 恶化到 −38.6%
——整体偏向低估，正是硬顶会被顶穿的方向。

## 量注入块

整库语料上的偏差不能直接套到注入块上（短、中文为主、每条 ≤120 字），
所以注入块单独量：

```bash
cargo test -p zhuo-server injection_measure -- --ignored --nocapture
python tools/token-calibration/check_blocks.py
```

第一步导出 60 块（固定语料 30 + 真实库 30）到 `target/injected_blocks.json`，
第二步逐块打 `/tokenize` 出偏差表，**并把门禁快照写回**
`crates/zhuo-server/tests/fixtures/injection_blocks.json`。2026-12-08 的结果：
整体 +11.8%，**0/60 低估**（全部高估），单块最大真实 462 token、估算 512 token，
600 token 硬顶顶不穿。

## 门禁口径

注入块的校准门禁只判两条（`cargo test --workspace` 每次都跑）：

| 判据 | 阈值 |
|---|---|
| 低估块数 | **= 0** |
| 整体偏差 | **≤ +15%** |

p95 是**诊断项**：打印出来，不参与判定——过估是这条估算器摆脱不掉的性质，
低估为零优先。

快照里**不存块正文**（一半的块来自用户自己的库），只存每块四类字符的数量与
真实 token 数：估算只取决于字符分类，凭计数表就能精确重算，所以换系数时
门禁立刻按新系数重新判定。改了系数或语料后重跑上面两条命令，把新快照一起提交。

> 换模型或换分词器后，这几个脚本要重跑：系数是跟分词器绑的。
