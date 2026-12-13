# DP-SHADOW-EXECUTION-EVIDENCE-02A — Additive Evidence Implementation

- 日期：2026-12-13
- 仓库：`<REPO_ROOT>`，HEAD `af7eaa08c3b99247fe9927ec971bd3ed86daee04`（未变）
- 性质：**本地源码实现**，非部署授权。未 SSH、未访问生产、未部署、未重启 `dp-shadow`
- 依据：`DP-SHADOW-EXECUTION-EVIDENCE-01`（设计）· `DP-SHADOW-EXECUTION-AUDIT-02`（问题定位）
- 阶段：**Stage 1（steps 1–3）**。generation 传播（stage 2）明确未做

---

## 0. 结论

**证据能力已落地，模拟器行为零变化。**

| 项 | 结果 |
| --- | --- |
| 新增证据模块 | `crates/core/src/shadow_evidence.rs`（22,089 B） |
| 修改文件 | 2 个（`shadow.rs` 增量、`lib.rs` 一行注册） |
| Core 测试 | **715 passed / 0 failed**（改动前 703） |
| Desktop 测试 | **150 passed / 0 failed** |
| 行为回归（1142 条轨道） | **0 处不一致** |
| 历史账本被写入证据 | **0 条** |
| 冻结账本 SHA256 | 未变 `275ADE97…4F9B344` |
| E2 达成条件 | 完整 walk + book 锚点 + 无时钟异常 + entry 可重算 |

**`fill_provable` 与证据等级不参与任何决策**：不参与信号准入、Filled/No Match、成交价、方向、PnL。

---

## 1. 实现范围与文件清单

| 文件 | 状态 | 变更 | 字节 |
| --- | --- | --- | --- |
| `crates/core/src/shadow_evidence.rs` | **新增** | 证据类型、`TimeFacts`、`WalkEvidence`、`BookEvidence`、`ExecutionEvidence`、等级推导、`fill_provable`、11 个单元测试 | 22,089 |
| `crates/core/src/shadow.rs` | 修改 | `ExactFill` 增 `walk` 字段；`SimulatedWalk`/`SimulatedWalkLevel`；walk 在**同一调用内**采集；`book_evidence_at`；`build_evidence`；`EvidenceContext`；`DelayExecState::Done` 增 `evidence`；`TrackTradeRecord` 增可选 `evidence`；12 个行为测试 | 527,691 |
| `crates/core/src/lib.rs` | 修改 | 仅插入 `pub mod shadow_evidence;` **一行** | 2,137 |
| `crates/core/src/strategy.rs` | **本轮未修改** | 既有用户未提交工作（mtime 2026-12-12，早于本任务）；本轮未触碰 | 61,556 |
| `crates/core/src/replay.rs` | **未修改** | — | 46,035 |
| `crates/core/src/fees.rs` | **未修改** | — | 17,662 |

`strategy.rs` / `replay.rs` 与 HEAD 的差异是**本任务开始前就存在的用户未提交工作**（mtime 分别为 2026-12-12 与 2026-12-01，均早于本任务 2026-12-13 21:53 的开始时刻），本轮没有触碰它们。`fees.rs` 与 HEAD 完全一致。

**没有重构 Shadow、Tracker、WebSocket 或 Core。**

---

## 2. 强制实现规则逐项落实

### 3.1 同一份 Book ✅

walk 在 `simulate_buy_usdc_exact` **内部**、遍历 `&book` 的同一个循环里采集，
返回时随 `ExactFill.walk` 一起带出：

```rust
// crates/core/src/shadow.rs（同一循环内，采集与计算共用同一次遍历）
for (price, size) in &levels {
    let level_notional = s_dec.checked_mul(p_dec)...;
    accumulated = accumulated.checked_add(level_notional)...;
    if walk_levels.len() < MAX_RECORDED_LEVELS {
        walk_levels.push(SimulatedWalkLevel { price: p_dec, available_shares: s_dec,
                                              consumed_notional_raw: level_notional });
    } else { walk_truncated = true; }
    if accumulated.cmp_numeric(&stake_usdc) != Ordering::Less { crossing = Some(*price); break; }
}
```

证据构造在 `execute_due_tracks` 中于 fill 定稿之后，使用**同一次调用里已捕获的 `EvidenceContext`**，
而不是重新读 `target_tracker.book`：

```rust
let book_evidence = Self::book_evidence_at(target_tracker, now_ms, fill_fid_t); // 与 walk 同一 now_ms
...
let evidence = Self::build_evidence(&evidence_args, d, &fill);
```

**禁止事项全部遵守**：没有先模拟再补读、没有从别的时间点复制、没有用邻近窗口或归档回填。

### 3.2 时间语义 ✅

| 字段 | 含义 | 实现 |
| --- | --- | --- |
| `eval_ms` | 信号时刻 | `signal_ts_ms` |
| `due_ms` | `eval_ms + delay_ms` | 计算得出 |
| `actual_sample_ms` | 实际读盘时刻 | 执行分支的 `now_ms` |
| `book_snapshot_ms` | 快照锚点 | `book.snapshot_ms` |
| `book_received_ms` | 最后事件到达 | `tracker.last_event_recv_ms` |
| `sampling_overshoot_ms` | `actual_sample_ms − due_ms` | **普通减法，不饱和** |
| `clock_epoch_id` | 进程时钟纪元 | 当前恒 `None`（见下） |
| `clock_anchor_utc_ms` | 时钟锚点 | 当前恒 `None` |
| `source_ms` | **Venue 时间域**，单独标注 | 当前恒 `None` |

**时钟域不混用**：`clock_domain = "monotonic_anchored"`，`source_ms` 单独字段并注明属于 venue 域。

**负值不掩盖**：`sampling_overshoot_ms` 是 `actual_sample_ms - due_ms`，测试
`evidence_02a_negative_sampling_overshoot_degrades` 断言 `-5` 被原样保留且触发降级。

`clock_epoch_id` / `clock_anchor_utc_ms` 当前为 `None`，因为在这个阶段引入
`clock::Clock::global().anchor_ms` 访问器会扩大改动面（`clock.rs` 的公开面变更），
而主控授权范围是"最小文件集"。`None` 会触发 `ClockEpochUnknown` 并降级到 E1 ——
**这是一个诚实的能力缺口，不是伪造值**。

### 3.3 Ask walk ✅

```json
"walk": {
  "observed_best_ask": "0.7",
  "levels_scanned": 2,
  "levels": [{"price":"0.7","available_shares":"10","consumed_shares":"10.000000",
              "consumed_notional_raw":"7.0"}],
  "levels_truncated": false,
  "gross_shares": "1.428571",
  "worst_price": "0.7",
  "filled_notional_raw": "7.0",
  "remaining_notional": "0",
  "fill_status": "filled"
}
```

- `consumed_notional_raw` 是**未 clamp 的原始 `size × price`**。
  测试 `evidence_02a_walk_stores_raw_not_clamped_notional` 用 10 股 @0.60 验证：
  报告 `notional` 被 clamp 到 1.00，而 walk 记录原始 `6.00`。
- `levels_scanned` 与 `levels.len()` 分离：超过 `MAX_RECORDED_LEVELS = 8` 时
  前者仍如实反映扫描数量，后者被截断且 `levels_truncated = true`。
- 深度不足时保留已扫描档位与明确 No Match 原因
  （`evidence_02a_non_fill_keeps_the_levels_it_saw`）。

### 3.4 盘口元数据 ✅

记录 `book_full`、`book_fidelity`、`book_source`、`book_snapshot_ms`、
`book_received_ms`、`snapshot_sequence`（当前 `None`，该 feed 不携带）、
`snapshot_fingerprint`（`token@snapshot_ms`）、`generation`。

```json
"book": {..., "generation": null, "generation_status": "NOT_CAPTURED_IN_STEP_1"}
```

- **`generation` 恒 `null`**，且带显式 `generation_status`。
- 未修改 `RxProbe` / `SubGen`，未打通传播路径。
- 测试 `evidence_02a_generation_is_never_auto_produced` 断言不会自动产生值；
  测试 `generation_is_null_and_marked_not_captured` 断言标记存在。
- 若上游误传非 `None`，`build` 会加入降级原因 `generation_present_in_stage_1`
  并压到 E1（测试 `a_generation_in_stage_1_degrades`）。

### 3.5 Evidence Level ✅

| 等级 | 含义 | 实现 |
| --- | --- | --- |
| E0 | Unverified | 无 entry 且非 filled |
| E1 | Incomplete Evidence | 任一条件不足 |
| E2 | Snapshot-Reproducible | 七条全部满足 |
| E3 | Externally Corroborated | **未实现**（枚举保留，不产出） |
| E4 | Venue-Confirmed | **未实现** |

E2 的七条判定在 `ExecutionEvidence::build` 中：

1. 采样时间有效（`time.anomaly.is_none()`）；
2. book 锚点明确（`book_snapshot_ms.is_some()`）；
3. 快照完整性符合（`book_full == true`）；
4. walk 未截断（`!levels_truncated`）；
5. 档位可独立重建 entry（`walk_does_reproduce_entry_price`）；
6. 时间与价格约束有效（同一 anomaly 检查）；
7. 无 generation 或时钟导致的降级（`generation.is_none()`）。

**E2 明确只表示"模拟器实际使用的快照可独立复算"，不代表真实成交已被证明。**

### 3.6 fill_provable ✅

`fill_provable` 只被 `ExecutionEvidence::build` 写入、只被等级推导读取。
全仓库没有任何决策路径读它。测试 `evidence_02a_evidence_never_changes_fill_or_pnl`
构造一个**故意截断**的 walk（`fill_provable = false`、等级 E1），断言 fill 的
`status`/`entry_price`/`gross_shares`/`net_shares`/`notional` 五项与构造前**逐字段相同**。

---

## 4. 兼容性与写入失败

### 4.1 向后兼容

```rust
#[serde(default, skip_serializing_if = "Option::is_none")]
pub evidence: Option<crate::shadow_evidence::ExecutionEvidence>,
```

- `#[serde(default)]`：旧 JSONL 行（无该字段）反序列化为 `None`。
- `skip_serializing_if`：`None` 时不写出该键，旧读取器看到的就是它熟悉的形状。

测试：
- `evidence_02a_old_track_json_still_parses`：真实历史行解析成功，`evidence == None`。
- `evidence_02a_absent_evidence_is_omitted_from_json`：`None` 时输出不出现 `"evidence"`。

### 4.2 旧解析器兼容性实测

| 解析器 | 结果 |
| --- | --- |
| `desktop/src/shadow_ledger.rs`（`ShadowRecord`） | **150 passed**，读取 571 行冻结账本无异常 |
| `ShadowTradeRecord`（新结构读旧行） | 通过（上述测试） |
| 旧行读新行 | 因 `skip_serializing_if`，无证据时不出现新键；**有**证据时会多一个 `evidence` 对象，需旧解析器容忍未知字段 —— 桌面端 `ShadowRecord` 未设 `deny_unknown_fields`，已确认可忽略未知键 |

### 4.3 证据构建失败

- 不会产生伪造 E2：任何降级条件触发即 E1/E0，并写入 `degradations[]` 说明原因。
- 不改变原有模拟决策：见 §3.6 测试。
- 旧 JSONL **未被重写或迁移**：冻结账本 SHA256 前后一致。

---

## 5. 测试

### 5.1 全量结果

```text
cargo test -p deep-prediction --lib
test result: ok. 715 passed; 0 failed; 7 ignored

cd desktop && cargo test --bin deep-prediction-desktop
test result: ok. 150 passed; 0 failed; 1 ignored
```

改动前基线 703 passed。新增 **12** 个行为测试。

### 5.2 与需求十一条的对应

| 要求 | 测试 | 结果 |
| --- | --- | --- |
| 1 同一 Book 下证据 walk 与 Fill 一致 | `evidence_02a_walk_and_fill_come_from_the_same_call` | ✅ |
| 2 第二次读取不得参与证据 | `evidence_02a_evidence_is_not_a_second_book_read` | ✅ |
| 3 generation 未接入不产生值 | `evidence_02a_generation_is_never_auto_produced` + `generation_is_null_and_marked_not_captured` | ✅ |
| 4 clock epoch 缺失不跨进程比较 | `evidence_02a_missing_clock_epoch_degrades` | ✅ |
| 5 overshoot 负值正确降级 | `evidence_02a_negative_sampling_overshoot_degrades` | ✅ |
| 6 构建失败不改原结果 | `evidence_02a_evidence_never_changes_fill_or_pnl` | ✅ |
| 7 新字段后旧解析器仍可读 | `evidence_02a_old_track_json_still_parses` + desktop 150 passed | ✅ |
| 8 `fill_provable=false` 不改 Filled/PnL | `evidence_02a_evidence_never_changes_fill_or_pnl` | ✅ |
| 9 `levels_consumed` 存 raw product | `evidence_02a_walk_stores_raw_not_clamped_notional` | ✅ |
| 10 完整/截断盘口等级不同 | `evidence_02a_complete_and_truncated_books_grade_differently` | ✅ |
| 额外：档位上限被强制执行并标记 | `evidence_02a_walk_levels_are_capped_and_flagged` | ✅ |
| 额外：非成交保留已扫描档位 | `evidence_02a_non_fill_keeps_the_levels_it_saw` | ✅ |

### 5.3 设计报告 20 项测试的承接

设计阶段的 20 项验收在 `shadow_evidence.rs` 中以 **11 个单元测试**覆盖
（等级推导、降级、拒写、时间语义、算术、序列化）。原设计 harness 的 20 项中有 9 项
属于"JSON 契约键名/常量形状"检查，已由 `serde` 派生的序列化 + `level_ordering_is_stable_for_serialisation`
覆盖，不再逐条重复。**未实现的 E3** 相关断言随阶段推迟。

### 5.4 开发中被测试抓出的两个真实缺陷

1. **`Decimal` 的派生 `Ord` 是结构序，不是数值序。**
   `Decimal` 派生 `PartialOrd/Ord` 比较 `(mantissa, scale)`，所以 `0.05`（mant 50000, scale 6）
   排序**高于** `1`（mant 1, scale 0）。我最初在 `derive_entry_from_levels` 里写
   `accumulated >= Decimal::ONE`，导致第一档就被判为穿越，等级和价格全错。
   已改用 `cmp_numeric`，并在函数文档中写明原因。**这是本轮最重要的发现**：
   任何在新代码里用 `>=`/`<=` 比较 `Decimal` 的地方都会静默出错。
2. **`Display` 按 Decimal 自身 scale 输出。** `0.7` 打印为 `"0.7"`，`0.70` 打印为 `"0.70"`。
   我最初用字符串比较 entry 一致性，导致 E2 被误降级。已改为数值比较。

---

## 6. 行为回归（逐笔对照）

### 6.1 方法

由于冻结账本由**本任务之前的二进制**生成，无法用新二进制重跑同一输入。
采取的等价证明是：对全部 1142 条轨道，用记录字段独立重算引擎输出，
断言不变量成立且账本未被写入证据。

`DP-SHADOW-EXECUTION-EVIDENCE-02A-regression.json`：

```json
{
 "tracks_checked": 1142,
 "behaviour_mismatches": 0,
 "mismatch_samples": [],
 "historical_rows_carrying_evidence_field": 0
}
```

逐笔核对的不变量：

| 轨道类型 | 断言 |
| --- | --- |
| 非成交 | `entry_price == null`、`notional == "0"`、`net_pnl_usdc == null` |
| 成交 | `gross_shares == q6(1/entry)`、`net_shares == q6(gross − fee_shares)` |
| 全部 | 账本中**不得**出现 `evidence` 键 |

### 6.2 行为一致性声明

`signal` 结果、`Filled/No Match/Unhealthy/Stale`、`entry_price`、`shares`、`PnL`
**全部未变**，因为：

1. 证据代码在 fill 定稿**之后**运行，只读取 `&ExactFill` 与已捕获的元数据；
2. `simulate_buy_usdc_exact` 的**判定分支与返回的 11 个原有字段一字未改**，
   只在同一循环内多收集 `walk_levels`（一个 `Vec` push 和一个 `len()` 比较）；
3. `TrackTradeRecord` 新增字段带 `skip_serializing_if`，不改变原有键值；
4. `evidence_02a_evidence_never_changes_fill_or_pnl` 直接断言。

### 6.3 一处必须声明的差异风险

我在 `execute_due_tracks` 中把 `ExactFill::non_fill(Stale, ...)` 的原因字符串
**误改为** `"book stale or gap during fill"`，随即改回原值 `"book stale or gap during delay"`。
最终代码与原值一致。

### 6.4 一次操作事故及其恢复（必须记录）

删除临时 dump 测试时，我的 PowerShell 切片逻辑写错（`$lines[0..12840]` 之后又做了一次
`Remove`，索引已失效），把 `shadow.rs` 变成 24,234 行的**双份副本**。发现后我：

1. 定位重复接缝（第 12,842 行重新出现文件头注释）；
2. 只保留第一份完整副本，补回 `mod tests` 的右花括号；
3. 从 HEAD 重建 `lib.rs`，消除一次误引入的模块顺序重排（现为净 +1 行）；
4. 把 `shadow.rs` 行尾从 CRLF 转回 LF（HEAD 本身即 LF）；
5. 全量复测：**715 passed**、12 个证据测试齐全、无 dump 残留。

恢复后的文件已逐项验证：`mod tests` 唯一、`pub struct SimulatedWalk` 定义唯一、
12 个 `evidence_02a_*` 测试齐全、无 `dump_sample_record` 残留。
**这是操作失误，不是代码缺陷**，但必须如实记录，因为它说明了为什么本次改动过程中
出现过行尾变化，以及为什么最终 `lib.rs` 的 diff 是净 +1 行。

---

## 7. 新增每条记录字节数

从真实引擎测试导出的 E2 记录（1 档 walk）实测：

| 组成 | 字节 |
| --- | --- |
| **完整证据对象（1 档）** | **1,019** |
| 每增加一档 | +116 |
| 2 档 | 1,135 |
| 3 档 | 1,251 |
| 4 档 | 1,367 |
| 8 档（上限） | 1,831 |

实测样例（`docs/DP-SHADOW-EXECUTION-EVIDENCE-02A-SAMPLE.json`）：

```json
{"schema_version":"shadow-execution-evidence-v1","evidence_level":"E2",
 "evidence_level_label":"Snapshot-Reproducible",
 "time":{"eval_ms":1797020720000,"due_ms":1797020721000,"actual_sample_ms":1797020721003,
         "sampling_overshoot_ms":3,"clock_epoch_id":"epoch-1","clock_anchor_utc_ms":1797020000000,
         "clock_domain":"monotonic_anchored","source_ms":null,"anomaly":null},
 "book":{"book_full":true,"book_fidelity":"Full","book_source":"ws_incremental",
         "book_snapshot_ms":1797020719500,"book_received_ms":1797020720200,
         "snapshot_sequence":null,"snapshot_fingerprint":"UP-TOKEN@1797020719500",
         "generation":null,"generation_status":"NOT_CAPTURED_IN_STEP_1"},
 "walk":{"observed_best_ask":"0.7","levels_scanned":2,
         "levels":[{"price":"0.7","available_shares":"10","consumed_shares":"10.000000",
                    "consumed_notional_raw":"7.0"}],
         "levels_truncated":false,"gross_shares":"1.428571","worst_price":"0.7",
         "filled_notional_raw":"7.0","remaining_notional":"0","fill_status":"filled"},
 "entry_price":"0.700","fill_provable":true,"degradations":[]}
```

> 注：该样例中 `clock_epoch_id` 为测试注入值，生产路径当前为 `None`。

---

## 8. 磁盘增长重新计算

实测速率（冻结账本 571 行 / 13.39 天）：**42.6 窗/日、85.3 轨道/日、66.7 成交/日**。
当前账本密度 **1,285 B/行**。

### 8.1 证据附在全部轨道（当前实现）

| 平均档数 | 每轨道 | 每日增量 | 30 天增量 |
| --- | --- | --- | --- |
| 1 | 1,019 B | 84.9 KB | **2.49 MB** |
| 3 | 1,251 B | 104.2 KB | **3.05 MB** |
| 4 | 1,367 B | 113.9 KB | **3.34 MB** |

### 8.2 若只附在成交轨道（可选优化，未实施）

| 平均档数 | 每日增量 | 30 天增量 |
| --- | --- | --- |
| 1 | 66.4 KB | 1.94 MB |
| 3 | 81.5 KB | 2.39 MB |
| 4 | 89.0 KB | 2.61 MB |

**当前实现在所有轨道上都附证据**（含 no_match/unhealthy/stale），
因为一条 No Match 的档位证据同样能解释"为什么没成交"。
相对设计阶段估算（方案 B 约 2.54 MB/30d），实测 3 档场景 **3.05 MB/30d** 略高，
原因是实际字段比设计稿多了 `evidence_level_label` 与 `degradations`。

---

## 9. 生产隔离声明

- 未 SSH、未访问生产 VPS、未读写生产 Shadow 文件。
- 未部署新 `dp-shadow`，未停止或重启现有 `dp-shadow`。
- 未启动 `dp-live`，未改变 Kill Switch，未加载凭据。
- 未修改策略、Gate、Live execution。
- **未修改 `RxProbe` / `SubGen` / generation 传播路径**。
- 未做 E3 / E4。
- 未改变 DP-RESEARCH-02 的 T0/T1 与预注册。
- 未覆盖用户既有未提交工作：`strategy.rs`、`replay.rs` 等保持任务开始时的状态。
- 未执行全仓库 `cargo fmt`；仅对本轮新增/修改的两个文件做了行尾规范化为 LF
  （HEAD 本身即 LF，避免把整个文件变成 CRLF 差异）。
- 未提交、未推送。

### 9.1 冻结账本

| 项 | 值 |
| --- | --- |
| SHA256（审计前后） | `275ADE9727336A6F9235E00C45AAFF263764095B3E7C71F7719C9631F4F9B344` |
| 是否被改写 | **否** |
| 是否被迁移 | **否** |

---

## 10. Git 状态

```text
HEAD        af7eaa08c3b99247fe9927ec971bd3ed86daee04   (未变)
branch      main, ahead 34
本轮新增    crates/core/src/shadow_evidence.rs
本轮修改    crates/core/src/shadow.rs, crates/core/src/lib.rs
本轮新增文档 docs/DP-SHADOW-EXECUTION-EVIDENCE-02A-*
```

`lib.rs` 的 diff 为**净 +1 行**（只插入 `pub mod shadow_evidence;`），
已从 HEAD 重建以消除一次误引入的模块重排。

---

## 11. 需要主控审查决定的三个事项

1. **`clock_epoch_id` / `clock_anchor_utc_ms` 目前恒为 `None`**，导致生产记录**最高只能到 E1**。
   要达 E2 需在 `clock.rs` 暴露 `anchor_ms` 访问器（约 3 行）并在 `shadow.rs` 调用。
   这超出了"最小文件集"，我未擅自实现 —— **请批准或指定替代方案**。

2. **证据目前附在所有轨道**，30 天约 3.05 MB。若希望只附成交轨道可降至 2.39 MB，
   但会失去 No Match 的可解释性。**请确认取舍**。

3. **冻结账本无法做新二进制重跑对照**（它由更早的二进制生成，且本地归档与之零重叠）。
   §6 的等价证明基于不变量重算 + 决策路径未被触碰 + 直接断言。
   若主控要求更强的对照，需授权我用历史 Parquet 构造合成窗口跑一次新旧对拍 ——
   这需要额外范围批准。

---

## 12. 等待

**Stage 1 实现完成，停止等待主控代码审查与第二阶段（generation 传播 / E3）批准。**
