# Token 系数校准

`crates/zhuo-memory/src/tokens.rs` 里那组系数（中文 0.85 / ASCII 0.20 / 数字 0.90 /
符号 0.75）就是这么定出来的，脚本在这儿，改系数时可以复跑。

## 前置

- 本机跑着 llama.cpp 的 HTTP 服务，提供 `POST /tokenize`
  （脚本里的 `ENDPOINT`，默认 `http://127.0.0.1:8080/tokenize`）
- 仓库里有真实语料：`data/global/zhuo-global.db`（记忆 + 世界书条目）
  和 `data/vault/**/*.md`（正文）

## 三个脚本

| 脚本 | 干什么 |
|---|---|
| `calibrate.py` | 三类字符（中文 / ASCII / 符号）最小二乘拟合，外加「任务书给的系数偏多少」 |
| `grid.py` | 四类字符的粗网格搜索，约束是整体偏差 ≤ +8% |
| `grid2.py` | 在 `grid.py` 基础上细网格搜索，同时压低「低估样本数」和「最坏低估幅度」——**定稿系数出自这里** |

`grid.py` 会把每条语料的真实 token 数缓存到同目录的 `tokens_cache.json`，
重复跑不再打 `/tokenize`。缓存是本地派生数据，不进版本库。

## 跑法

```bash
python tools/token-calibration/calibrate.py
python tools/token-calibration/grid.py
python tools/token-calibration/grid2.py
```

`grid2.py` 末尾会打印「当前选定」那组系数的完整统计（整体偏差 / p05 / p50 / p95 /
最坏低估 / 低估样本数），和 `tokens.rs` 注释里写的数字对得上。

> 换模型或换分词器后，这三个脚本要重跑：系数是跟分词器绑的。
