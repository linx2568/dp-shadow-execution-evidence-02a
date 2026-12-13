# DP-SHADOW-EXECUTION-EVIDENCE-02A — Data Dictionary

Implementation-accurate reference for the stage-1 execution evidence attached to
each Shadow track record.

Source of truth: `crates/core/src/shadow_evidence.rs` and the evidence capture in
`crates/core/src/shadow.rs`.

---

## 1. Where the evidence attaches

```jsonc
// shadow_trades.jsonl — one line per settled window
{
  "slug": "...", "window_start_ms": 0, "signal_ts_ms": 0, "side": "Up", ...,
  "tracks": {
    "250ms":  { "delay_ms": 250,  "status": "filled", ..., "evidence": { /* this */ } },
    "1000ms": { "delay_ms": 1000, "status": "no_match", ..., "evidence": { /* this */ } }
  }
}
```

`evidence` is `Option`, `#[serde(default, skip_serializing_if = "Option::is_none")]`:

- an old line without the key parses to `None`;
- a record that could not be built writes **no key at all** rather than a
  partial object.

---

## 2. `time` — four instants, three domains

| Field | Type | Source in code | Meaning |
| --- | --- | --- | --- |
| `eval_ms` | i64 | `signal.signal_ts_ms` | signal instant |
| `due_ms` | i64 | `eval_ms + delay_ms` | when the track became eligible |
| `actual_sample_ms` | i64 | `now_ms` of the executing poll | **when the book was really read** |
| `sampling_overshoot_ms` | i64 | `actual_sample_ms − due_ms` | plain subtraction; **negative is kept** |
| `clock_epoch_id` | string? | constant `None` in stage 1 | process clock identity |
| `clock_anchor_utc_ms` | i64? | constant `None` in stage 1 | anchor wall time |
| `clock_domain` | enum | `monotonic_anchored` | which clock produced the sample |
| `source_ms` | i64? | constant `None` in stage 1 | **venue domain**, never mixed |
| `anomaly` | enum? | derived | first failing check, else `null` |

### 2.1 Clock domains

Three domains exist in this system and must never be subtracted from each other:

| Domain | Producer | Used for |
| --- | --- | --- |
| `recv_ms` | `clock::now_ms()` at frame read (`collector.rs:611`) | event ordering, `book_snapshot_ms`, `book_received_ms` |
| engine poll | `clock::now_ms()` in the shadow loop (`shadow.rs:6022`) | `actual_sample_ms` |
| `source_ms` | the venue, carried on the wire | recorded only; different domain |

`clock::now_ms()` is `anchor_ms + Instant::elapsed` (`clock.rs:49-51`): the wall
clock is read once at startup, so the value is monotone within a process and
cannot step backwards on an NTP correction.

**Consequence:** `actual_sample_ms` and the two book timestamps are in the same
domain, so their differences (`sampling_overshoot_ms`, and the ages a reviewer
derives) are sound. `source_ms` is not.

### 2.2 Anomaly values and effect

| Value | Trigger | Effect |
| --- | --- | --- |
| `sample_before_signal` | `actual_sample_ms < eval_ms` | cap at E1 |
| `sample_after_window_end` | `actual_sample_ms >= window_end_ms` | cap at E1 |
| `negative_sampling_overshoot` | `actual_sample_ms < due_ms` | cap at E1; the negative overshoot is preserved |
| `clock_epoch_unknown` | `clock_epoch_id.is_none()` | cap at E1 |

The order matters: the first matching condition wins, so a sample before the
signal reports that rather than a merely negative overshoot.

**No saturating arithmetic is used anywhere in this path.** A negative overshoot
is data about a clock defect, and clamping it to 0 would erase the only evidence
of the defect.

---

## 3. `book` — the snapshot the walk consumed

| Field | Type | Source | Null means |
| --- | --- | --- | --- |
| `book_full` | bool | `point_fidelity(now_ms).class == Full` | — |
| `book_fidelity` | enum | same call | — |
| `book_source` | string | `ws_incremental` when an event has been applied, else `none` | — |
| `book_snapshot_ms` | i64? | `book.snapshot_ms` | no surviving anchor (gap or delta-only) |
| `book_received_ms` | i64? | `tracker.last_event_recv_ms` | no event applied |
| `snapshot_sequence` | u64? | **always `null`** | this feed carries no venue sequence |
| `snapshot_fingerprint` | string? | `"{token}@{snapshot_ms}"` | no anchor |
| `generation` | u64? | **always `null`** in stage 1 | not captured |
| `generation_status` | const | `"NOT_CAPTURED_IN_STEP_1"` | — |

### 3.1 Why generation is null

`IncrementalBookTracker` (`strategy.rs:885`) has no generation field. The
connection generation lives in `RxProbe`/`SubGen` (`shadow.rs:278-355`), a
separate structure that tracks socket liveness, not book provenance.

Wiring that through is **stage 2** and is explicitly out of scope. `null` plus an
explicit status is the honest representation: a fabricated `0` or a copied
"current" generation would make an unattributed book look attributed.

If a caller ever supplies a generation in stage 1, `build` adds
`generation_present_in_stage_1` to `degradations` and caps the record at E1.

---

## 4. `walk` — the FOK walk actually performed

Captured **inside** `simulate_buy_usdc_exact`, in the same loop that computes the
fill, over the same `&Book`. It is never reconstructed from a later read.

| Field | Type | Meaning |
| --- | --- | --- |
| `observed_best_ask` | string? | cheapest ask when the walk began, before any level was consumed |
| `levels_scanned` | usize | ask levels the book held (may exceed `levels.len()`) |
| `levels[]` | array (≤8) | every level examined, ascending by price |
| `levels[].price` | string | level price |
| `levels[].available_shares` | string | size on the book at that level |
| `levels[].consumed_shares` | string | `consumed_notional_raw / price`, 6 dp half-even |
| `levels[].consumed_notional_raw` | string | **RAW** `size × price` |
| `levels_truncated` | bool | recording stopped at `MAX_RECORDED_LEVELS = 8` |
| `gross_shares` | string | shares the fill produced |
| `worst_price` | string? | deepest level touched |
| `filled_notional_raw` | string | running total when the walk stopped, unclamped |
| `remaining_notional` | string | `stake − filled_notional_raw`, floored at 0 |
| `fill_status` | enum | `filled` / `no_match` / `unhealthy` / `stale` |

### 4.1 Raw product vs clamped notional — the critical distinction

The engine accumulates the **raw** product:

```rust
// shadow.rs, inside simulate_buy_usdc_exact
let level_notional = s_dec.checked_mul(p_dec)...;   // raw size * price
accumulated = accumulated.checked_add(level_notional)...;
```

but clamps the **reported** value:

```rust
let notional = if raw_notional > stake_usdc { stake_usdc } else { raw_notional };
```

`consumed_notional_raw` records the raw product. Using the clamped `notional`
here would break offline re-derivation exactly at the crossing level, because the
clamped total can sit below the stake.

Verified by `evidence_02a_walk_stores_raw_not_clamped_notional`: a 10-share
level at 0.60 reports `notional = 1` (clamped) while the walk records `6`.

### 4.2 Truncation

At 8 levels the recording stops and `levels_truncated = true`, while
`levels_scanned` still reports the true count. A truncated walk can never support
E2: an unrecorded tail could have changed the crossing price.

---

## 5. `entry_price`, `fill_provable`, `degradations`

| Field | Type | Meaning |
| --- | --- | --- |
| `entry_price` | string? | the price the simulator produced, echoed for comparison |
| `fill_provable` | bool | the recorded walk alone covers the 1 USDC stake **and** reproduces `entry_price` |
| `degradations` | string[] | every reason the record fell short of E2 |

### 5.1 `fill_provable` is classification only

It is set by `ExecutionEvidence::build` and read only by level derivation. No
decision path reads it:

- not the signal gate;
- not the Filled / No Match decision;
- not the entry price;
- not the direction;
- not the PnL.

Enforced by `evidence_02a_evidence_never_changes_fill_or_pnl`, which builds an
evidence record with `fill_provable = false` and asserts the fill's
`status`/`entry_price`/`gross_shares`/`net_shares`/`notional` are unchanged.

### 5.2 Degradation reasons

| Reason | Meaning |
| --- | --- |
| `time_anomaly:<name>` | a clock check failed |
| `generation_present_in_stage_1` | upstream supplied a generation before stage 2 |
| `no_book_snapshot_anchor` | `book_snapshot_ms` is null |
| `walk_truncated` | recording hit the 8-level cap |
| `filled_without_recorded_levels` | a `filled` record with an empty walk |
| `walk_does_not_reproduce_entry_price` | the walk derives a different price than was recorded |

---

## 6. Evidence levels

| Level | Label | Requires |
| --- | --- | --- |
| E0 | Unverified | no entry price and not `filled` |
| E1 | Incomplete Evidence | any E2 condition unmet |
| E2 | Snapshot-Reproducible | all seven conditions below |
| E3 | Externally Corroborated | **not produced in stage 1** |
| E4 | Venue-Confirmed | **not produced in stage 1** |

### 6.1 The seven E2 conditions

1. sampling time valid — `time.anomaly.is_none()` and `monotonic`;
2. book identity anchor present — `book_snapshot_ms.is_some()`;
3. snapshot completeness — `book_full == true`;
4. walk not truncated — `!levels_truncated`;
5. levels independently rebuild `entry_price`, shares and notional — numeric equality against `derive_entry_from_levels`;
6. time and price constraints valid — same anomaly gate as (1);
7. no generation or clock downgrade — `generation.is_none()`.

E2 means **the simulator's own snapshot can be re-executed offline**. It does
**not** mean the fill was achievable in the real market; that would require E3.

### 6.2 Level derivation is a pure function of captured data

`build` computes the level; no caller may assert one. A record that claims more
than its data supports is downgraded rather than written as-is.

---

## 7. Decimal semantics every reader must know

`crate::money::Decimal` **derives** `PartialEq/Eq/PartialOrd/Ord` over
`(mantissa, scale)`. That is a *structural* order, not a numeric one:

```text
0.05  ->  mant = 50000, scale = 6
1     ->  mant = 1,     scale = 0
structural order: 0.05 > 1        <-- wrong numerically
```

Therefore:

- **never** compare two `Decimal` values with `>`, `<`, `>=`, `<=`, `==`;
- always use `cmp_numeric()`;
- `Display` prints at the value's own scale, so `0.7` renders as `"0.7"` and
  `0.70` as `"0.70"` — never compare decimal values as strings.

Both mistakes were made and caught during this implementation; the code now uses
`cmp_numeric` everywhere and compares numeric equality rather than text.

---

## 8. Backwards compatibility

| Reader | Behaviour on a line with `evidence` | Behaviour on a line without |
| --- | --- | --- |
| `TrackTradeRecord` (this crate) | parses the object | `evidence == None` |
| `desktop::shadow_ledger::ShadowRecord` | ignores the unknown key (no `deny_unknown_fields`) | unchanged |
| Any older binary | ignores the unknown key | unchanged |

Writers never rewrite or migrate existing JSONL. The frozen ledger's SHA256 is
unchanged by this implementation.

---

## 9. Size

| Shape | Bytes added per track |
| --- | --- |
| 1-level walk (E2) | 1,019 |
| each additional level | +116 |
| 3-level typical | 1,251 |
| 8-level cap | 1,831 |

See the report for the recomputed 30-day growth at the measured rate of
85.3 tracks/day.

---

## 10. Limits of stage 1

1. `generation` is absent, so production records cannot exceed **E1** until
   `clock`/`RxProbe` wiring is approved (stage 2).
2. `clock_epoch_id` / `clock_anchor_utc_ms` are `None`, which also forces E1 via
   `clock_epoch_unknown`.
3. No external corroboration exists, so **E3 is unreachable** by construction.
4. `snapshot_sequence` is always `null`: this feed does not publish one.
