//! Execution evidence for simulated Shadow fills — stage 1 (additive only).
//!
//! ## Why this exists
//!
//! DP-SHADOW-EXECUTION-AUDIT-02 showed that the historical ledger records a fill
//! *price* but nothing about the book that produced it: no depth, no quote age,
//! no level list, no generation. A reviewer could reproduce the PnL arithmetic
//! and nothing else.
//!
//! This module defines the record that closes that gap. It is deliberately
//! **additive**: nothing here is consulted by the signal gate, the fill decision,
//! the entry price, the share count or the PnL. `fill_provable` exists only to
//! classify evidence quality; it must never change a trading decision.
//!
//! ## The one rule that matters
//!
//! The walk recorded here is the walk the simulator **actually performed**, in
//! the same call, over the same `&Book`. It is not reconstructed afterwards from
//! a second book read, because a second read could observe a different book and
//! would silently attribute one snapshot's levels to another snapshot's fill.
//!
//! ## Stage-1 limits
//!
//! `generation` is `None` with `generation_status = NOT_CAPTURED_IN_STEP_1`.
//! Wiring `RxProbe` into the book tracker is stage 2 and is explicitly out of
//! scope here. Filling in a default or a "current" generation would be worse
//! than a null: it would make an unattributed book look attributed.

use serde::{Deserialize, Serialize};

use crate::money::Decimal;

/// Schema identifier written into every evidence record.
pub const EVIDENCE_SCHEMA_VERSION: &str = "shadow-execution-evidence-v1";

/// Why a generation is absent. Stage 1 cannot attribute one, and says so.
pub const GENERATION_STATUS_STEP_1: &str = "NOT_CAPTURED_IN_STEP_1";

/// Maximum ask levels recorded per walk.
///
/// Bounded so a pathological book cannot inflate the ledger. When the walk stops
/// at this cap, `levels_truncated` is set and the record can no longer claim E2:
/// an unrecorded tail could have changed the crossing price.
pub const MAX_RECORDED_LEVELS: usize = 8;

/// How much of a fill can be independently re-derived from the record.
///
/// Ordered: each level requires everything below it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum EvidenceLevel {
    /// No usable execution evidence.
    E0,
    /// Some evidence, but not enough to rebuild the walk.
    E1,
    /// The simulator's own snapshot can be re-executed offline.
    /// **This does not prove the fill was achievable in the real market.**
    E2,
    /// E2 plus corroboration from outside the tracker. Not implemented in stage 1.
    E3,
    /// Confirmed by the venue. Not implemented.
    E4,
}

impl EvidenceLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::E0 => "E0",
            Self::E1 => "E1",
            Self::E2 => "E2",
            Self::E3 => "E3",
            Self::E4 => "E4",
        }
    }

    /// Human-readable name used in reports and diagnostics.
    pub fn label(self) -> &'static str {
        match self {
            Self::E0 => "Unverified",
            Self::E1 => "Incomplete Evidence",
            Self::E2 => "Snapshot-Reproducible",
            Self::E3 => "Externally Corroborated",
            Self::E4 => "Venue-Confirmed",
        }
    }

    /// Downgrade only. A record may never claim more than its data supports.
    pub fn capped_at(self, ceiling: EvidenceLevel) -> EvidenceLevel {
        if self > ceiling {
            ceiling
        } else {
            self
        }
    }
}

/// A clock or timestamp defect that must degrade the evidence rather than be
/// hidden by saturating arithmetic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimeAnomaly {
    /// `actual_sample_ms < due_ms`. Kept as a negative overshoot, never clamped.
    NegativeSamplingOvershoot,
    /// `actual_sample_ms < signal_ts_ms`: sampled before the signal existed.
    SampleBeforeSignal,
    /// `actual_sample_ms >= window_end_ms` yet the track executed.
    SampleAfterWindowEnd,
    /// The clock epoch is unknown, so cross-process comparison is invalid.
    ClockEpochUnknown,
}

impl TimeAnomaly {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NegativeSamplingOvershoot => "negative_sampling_overshoot",
            Self::SampleBeforeSignal => "sample_before_signal",
            Self::SampleAfterWindowEnd => "sample_after_window_end",
            Self::ClockEpochUnknown => "clock_epoch_unknown",
        }
    }
}

/// Which clock produced the sample instant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClockDomain {
    /// `clock::now_ms()`: anchor + `Instant::elapsed`, monotone per process.
    MonotonicAnchored,
    /// A value injected by a test or replay harness.
    Injected,
}

impl ClockDomain {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MonotonicAnchored => "monotonic_anchored",
            Self::Injected => "injected",
        }
    }
}

/// Time facts for one execution sample.
///
/// Four distinct instants, never substituted for one another:
/// * `eval_ms` — the signal instant;
/// * `due_ms` — `eval_ms + delay_ms`, when the track became eligible;
/// * `actual_sample_ms` — when the executing branch actually read the book;
/// * `source_ms` — the *venue's* own timestamp, a different clock domain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeFacts {
    pub eval_ms: i64,
    pub due_ms: i64,
    pub actual_sample_ms: i64,
    /// `actual_sample_ms - due_ms`. Negative is legal data, preserved as-is.
    pub sampling_overshoot_ms: i64,
    pub clock_epoch_id: Option<String>,
    pub clock_anchor_utc_ms: Option<i64>,
    pub clock_domain: ClockDomain,
    /// Venue-provided timestamp, if any. **Not** the same domain as the rest.
    pub source_ms: Option<i64>,
    pub anomaly: Option<TimeAnomaly>,
}

impl TimeFacts {
    /// Compute the facts for one sample, recording anomalies instead of hiding them.
    pub fn new(
        eval_ms: i64,
        due_ms: i64,
        actual_sample_ms: i64,
        window_end_ms: i64,
        clock_epoch_id: Option<String>,
        clock_anchor_utc_ms: Option<i64>,
        clock_domain: ClockDomain,
        source_ms: Option<i64>,
    ) -> Self {
        // Plain subtraction: a negative overshoot is data, not an error to clamp.
        let sampling_overshoot_ms = actual_sample_ms - due_ms;
        let anomaly = if actual_sample_ms < eval_ms {
            Some(TimeAnomaly::SampleBeforeSignal)
        } else if actual_sample_ms >= window_end_ms {
            Some(TimeAnomaly::SampleAfterWindowEnd)
        } else if sampling_overshoot_ms < 0 {
            Some(TimeAnomaly::NegativeSamplingOvershoot)
        } else if clock_epoch_id.is_none() {
            Some(TimeAnomaly::ClockEpochUnknown)
        } else {
            None
        };
        Self {
            eval_ms,
            due_ms,
            actual_sample_ms,
            sampling_overshoot_ms,
            clock_epoch_id,
            clock_anchor_utc_ms,
            clock_domain,
            source_ms,
            anomaly,
        }
    }
}

/// One ask level touched by the FOK walk.
///
/// `consumed_notional_raw` is the **unclamped** `size * price` product the engine
/// accumulated. The reported `notional` field elsewhere is clamped to the stake;
/// using that clamped value here would break offline re-derivation exactly at the
/// crossing level.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WalkLevel {
    pub price: String,
    pub available_shares: String,
    pub consumed_shares: String,
    pub consumed_notional_raw: String,
}

/// The FOK walk the simulator actually performed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WalkEvidence {
    pub observed_best_ask: Option<String>,
    pub levels_scanned: usize,
    pub levels: Vec<WalkLevel>,
    pub levels_truncated: bool,
    pub gross_shares: String,
    pub worst_price: Option<String>,
    pub filled_notional_raw: String,
    pub remaining_notional: String,
    pub fill_status: String,
}

/// The book the walk consumed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BookEvidence {
    pub book_full: bool,
    pub book_fidelity: String,
    pub book_source: String,
    pub book_snapshot_ms: Option<i64>,
    pub book_received_ms: Option<i64>,
    pub snapshot_sequence: Option<u64>,
    pub snapshot_fingerprint: Option<String>,
    /// Always `None` in stage 1; see `generation_status`.
    pub generation: Option<u64>,
    pub generation_status: String,
}

/// Full evidence record attached to one track of one settled trade.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExecutionEvidence {
    pub schema_version: String,
    pub evidence_level: String,
    pub evidence_level_label: String,
    pub time: TimeFacts,
    pub book: BookEvidence,
    pub walk: WalkEvidence,
    pub entry_price: Option<String>,
    pub fill_provable: bool,
    /// Diagnostics explaining any downgrade. Empty when the record is clean.
    pub degradations: Vec<String>,
}

impl ExecutionEvidence {
    /// Build a record and derive its level strictly from what was captured.
    ///
    /// `actual_entry_price` is the price the simulator produced. The walk must
    /// independently reproduce it; if it does not, the record cannot be E2.
    #[allow(clippy::too_many_arguments)]
    pub fn build(
        time: TimeFacts,
        book: BookEvidence,
        walk: WalkEvidence,
        actual_entry_price: Option<&Decimal>,
    ) -> Self {
        let mut degradations: Vec<String> = Vec::new();

        if let Some(anomaly) = time.anomaly {
            degradations.push(format!("time_anomaly:{}", anomaly.as_str()));
        }
        if book.generation.is_some() {
            // Stage 1 must never attribute a generation.
            degradations.push("generation_present_in_stage_1".to_string());
        }
        if book.book_snapshot_ms.is_none() {
            degradations.push("no_book_snapshot_anchor".to_string());
        }
        if walk.levels_truncated {
            degradations.push("walk_truncated".to_string());
        }
        if walk.levels.is_empty() && walk.fill_status == "filled" {
            degradations.push("filled_without_recorded_levels".to_string());
        }

        // Independent re-derivation of the entry price from the recorded walk.
        // Compared numerically, not as text: `Display` prints at the Decimal's
        // own scale (`0.7` vs `0.70`), and evidence must not depend on how a
        // value happened to be written.
        let derived = derive_entry_from_levels(&walk_levels_to_pairs(&walk));
        let entry_matches = match (derived, actual_entry_price) {
            (Some(d), Some(a)) => d
                .parse::<Decimal>()
                .map(|x| x.cmp_numeric(a) == std::cmp::Ordering::Equal)
                .unwrap_or(false),
            _ => false,
        };
        if !entry_matches && walk.fill_status == "filled" {
            degradations.push("walk_does_not_reproduce_entry_price".to_string());
        }

        let fill_provable = fill_provable(&walk, actual_entry_price);

        // Level derivation. E2 needs every one of the seven conditions.
        let level = if actual_entry_price.is_none() && walk.fill_status != "filled" {
            EvidenceLevel::E0
        } else if time.anomaly.is_some()
            || book.book_snapshot_ms.is_none()
            || walk.levels_truncated
            || walk.levels.is_empty()
            || !entry_matches
            || book.generation.is_some()
        {
            EvidenceLevel::E1
        } else if !book.book_full || !fill_provable {
            EvidenceLevel::E1
        } else {
            EvidenceLevel::E2
        };

        Self {
            schema_version: EVIDENCE_SCHEMA_VERSION.to_string(),
            evidence_level: level.as_str().to_string(),
            evidence_level_label: level.label().to_string(),
            time,
            book,
            walk,
            entry_price: actual_entry_price.map(|v| v.to_string()),
            fill_provable,
            degradations,
        }
    }
}

/// Convert walk levels into `(price, size)` pairs for re-derivation.
fn walk_levels_to_pairs(walk: &WalkEvidence) -> Vec<(String, String, String)> {
    walk.levels
        .iter()
        .map(|l| {
            (
                l.price.clone(),
                l.consumed_shares.clone(),
                l.consumed_notional_raw.clone(),
            )
        })
        .collect()
}

/// Re-derive the crossing price from the recorded walk.
///
/// Mirrors the engine rule exactly: accumulate the raw `size * price` products
/// in ascending price order and return the price of the level where the running
/// total first reaches the stake.
///
/// Comparisons use [`Decimal::cmp_numeric`], never the derived `Ord`: `Decimal`
/// derives a *structural* ordering over `(mantissa, scale)`, so `0.05`
/// (mant 50000, scale 6) sorts above `1` (mant 1, scale 0). Using `>=` here
/// would report a crossing on the very first level.
pub fn derive_entry_from_levels(levels: &[(String, String, String)]) -> Option<String> {
    let mut accumulated = Decimal::ZERO;
    for (price, _shares, raw) in levels {
        let Ok(notional) = raw.parse::<Decimal>() else {
            return None;
        };
        accumulated = accumulated.checked_add(notional).ok()?;
        if accumulated.cmp_numeric(&Decimal::ONE) != std::cmp::Ordering::Less {
            return Some(price.clone());
        }
    }
    None
}

/// True only when the recorded walk itself covers the 1 USDC stake.
///
/// **Classification only.** This value must never gate a signal, a fill, an
/// entry price or a PnL — see the module docs.
pub fn fill_provable(walk: &WalkEvidence, actual_entry_price: Option<&Decimal>) -> bool {
    if walk.levels_truncated || walk.levels.is_empty() {
        return false;
    }
    if walk.fill_status != "filled" {
        return false;
    }
    let derived = derive_entry_from_levels(&walk_levels_to_pairs(walk));
    match (derived, actual_entry_price) {
        (Some(d), Some(a)) => d
            .parse::<Decimal>()
            .map(|x| x.cmp_numeric(a) == std::cmp::Ordering::Equal)
            .unwrap_or(false),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::money::Decimal;

    fn dec(s: &str) -> Decimal {
        s.parse().expect("decimal")
    }

    fn time_ok() -> TimeFacts {
        TimeFacts::new(
            1_797_020_720_000,
            1_797_020_721_000,
            1_797_020_721_003,
            1_797_020_730_000,
            Some("epoch-test".to_string()),
            Some(1_797_000_000_000),
            ClockDomain::MonotonicAnchored,
            None,
        )
    }

    fn book_ok() -> BookEvidence {
        BookEvidence {
            book_full: true,
            book_fidelity: "Full".to_string(),
            book_source: "ws_incremental".to_string(),
            book_snapshot_ms: Some(1_797_020_719_500),
            book_received_ms: Some(1_797_020_720_200),
            snapshot_sequence: None,
            snapshot_fingerprint: Some("snap-abc".to_string()),
            generation: None,
            generation_status: GENERATION_STATUS_STEP_1.to_string(),
        }
    }

    fn level(price: &str, avail: &str, consumed: &str, raw: &str) -> WalkLevel {
        WalkLevel {
            price: price.to_string(),
            available_shares: avail.to_string(),
            consumed_shares: consumed.to_string(),
            consumed_notional_raw: raw.to_string(),
        }
    }

    fn walk_ok() -> WalkEvidence {
        // 1.428571 * 0.70 = 1.000000 (raw product, unclamped)
        WalkEvidence {
            observed_best_ask: Some("0.700000".to_string()),
            levels_scanned: 1,
            levels: vec![level("0.700000", "1.428571", "1.428571", "1.000000")],
            levels_truncated: false,
            gross_shares: "1.428571".to_string(),
            worst_price: Some("0.700000".to_string()),
            filled_notional_raw: "1.000000".to_string(),
            remaining_notional: "0.000000".to_string(),
            fill_status: "filled".to_string(),
        }
    }

    #[test]
    fn complete_evidence_is_e2() {
        let e = ExecutionEvidence::build(time_ok(), book_ok(), walk_ok(), Some(&dec("0.70")));
        assert_eq!(e.evidence_level, "E2");
        assert_eq!(e.evidence_level_label, "Snapshot-Reproducible");
        assert!(e.fill_provable);
        assert!(e.degradations.is_empty(), "{:?}", e.degradations);
    }

    #[test]
    fn generation_is_null_and_marked_not_captured() {
        let e = ExecutionEvidence::build(time_ok(), book_ok(), walk_ok(), Some(&dec("0.70")));
        assert!(e.book.generation.is_none(), "stage 1 must not invent a generation");
        assert_eq!(e.book.generation_status, GENERATION_STATUS_STEP_1);
    }

    #[test]
    fn a_generation_in_stage_1_degrades() {
        let mut b = book_ok();
        b.generation = Some(9);
        let e = ExecutionEvidence::build(time_ok(), b, walk_ok(), Some(&dec("0.70")));
        assert_eq!(e.evidence_level, "E1");
        assert!(e
            .degradations
            .iter()
            .any(|d| d == "generation_present_in_stage_1"));
    }

    #[test]
    fn negative_overshoot_is_preserved_and_degrades() {
        let t = TimeFacts::new(
            1_797_020_720_000,
            1_797_020_721_000,
            1_797_020_720_995, // 5 ms BEFORE due
            1_797_020_730_000,
            Some("epoch-test".to_string()),
            Some(1_797_000_000_000),
            ClockDomain::MonotonicAnchored,
            None,
        );
        assert_eq!(t.sampling_overshoot_ms, -5, "must not saturate to 0");
        assert_eq!(t.anomaly, Some(TimeAnomaly::NegativeSamplingOvershoot));
        let e = ExecutionEvidence::build(t, book_ok(), walk_ok(), Some(&dec("0.70")));
        assert_eq!(e.evidence_level, "E1");
    }

    #[test]
    fn clock_epoch_missing_is_flagged() {
        let t = TimeFacts::new(
            1_797_020_720_000,
            1_797_020_721_000,
            1_797_020_721_003,
            1_797_020_730_000,
            None, // no epoch
            None,
            ClockDomain::MonotonicAnchored,
            None,
        );
        assert_eq!(t.anomaly, Some(TimeAnomaly::ClockEpochUnknown));
        let e = ExecutionEvidence::build(t, book_ok(), walk_ok(), Some(&dec("0.70")));
        assert_eq!(e.evidence_level, "E1");
    }

    #[test]
    fn truncated_walk_caps_at_e1() {
        let mut w = walk_ok();
        w.levels_truncated = true;
        let e = ExecutionEvidence::build(time_ok(), book_ok(), w, Some(&dec("0.70")));
        assert_eq!(e.evidence_level, "E1");
        assert!(!e.fill_provable);
    }

    #[test]
    fn walk_that_does_not_reproduce_entry_degrades() {
        let e = ExecutionEvidence::build(time_ok(), book_ok(), walk_ok(), Some(&dec("0.23")));
        assert_eq!(e.evidence_level, "E1");
        assert!(!e.fill_provable);
        assert!(e
            .degradations
            .iter()
            .any(|d| d == "walk_does_not_reproduce_entry_price"));
    }

    #[test]
    fn missing_snapshot_anchor_degrades() {
        let mut b = book_ok();
        b.book_snapshot_ms = None;
        let e = ExecutionEvidence::build(time_ok(), b, walk_ok(), Some(&dec("0.70")));
        assert_eq!(e.evidence_level, "E1");
    }

    #[test]
    fn non_fill_without_entry_is_e0() {
        let w = WalkEvidence {
            observed_best_ask: Some("0.900000".to_string()),
            levels_scanned: 1,
            levels: vec![level("0.900000", "0.500000", "0.500000", "0.450000")],
            levels_truncated: false,
            gross_shares: "0".to_string(),
            worst_price: Some("0.900000".to_string()),
            filled_notional_raw: "0.450000".to_string(),
            remaining_notional: "0.550000".to_string(),
            fill_status: "no_match".to_string(),
        };
        let e = ExecutionEvidence::build(time_ok(), book_ok(), w, None);
        assert_eq!(e.evidence_level, "E0");
        assert!(!e.fill_provable);
    }

    #[test]
    fn multi_level_walk_derives_crossing_price() {
        // Ascending asks. Cumulative raw notional: 0.05, then 0.65, then 1.26.
        // The stake (1.00) is first reached at the THIRD level, so the crossing
        // price is 0.70 — the price the engine would have recorded.
        let w = WalkEvidence {
            observed_best_ask: Some("0.500000".to_string()),
            levels_scanned: 3,
            levels: vec![
                level("0.500000", "0.100000", "0.100000", "0.050000"),
                level("0.600000", "1.000000", "1.000000", "0.600000"),
                level("0.700000", "0.800000", "0.800000", "0.560000"),
            ],
            levels_truncated: false,
            gross_shares: "1.428571".to_string(),
            worst_price: Some("0.700000".to_string()),
            filled_notional_raw: "1.210000".to_string(),
            remaining_notional: "0.000000".to_string(),
            fill_status: "filled".to_string(),
        };
        let pairs = walk_levels_to_pairs(&w);
        assert_eq!(derive_entry_from_levels(&pairs).as_deref(), Some("0.700000"));
    }

    #[test]
    fn level_ordering_is_stable_for_serialisation() {
        let e = ExecutionEvidence::build(time_ok(), book_ok(), walk_ok(), Some(&dec("0.70")));
        let a = serde_json::to_string(&e).expect("serialise");
        let b = serde_json::to_string(&e).expect("serialise");
        assert_eq!(a, b);
        assert!(a.contains("\"generation\":null"));
        assert!(a.contains("NOT_CAPTURED_IN_STEP_1"));
        assert!(a.contains("\"consumed_notional_raw\":\"1.000000\""));
    }
}
