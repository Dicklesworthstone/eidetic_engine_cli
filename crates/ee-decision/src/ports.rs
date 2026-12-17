//! Injected capability ports for the portable Eidetic Engine decision library.
//!
//! Callers inject all six runtime capabilities:
//! 1. [`EligibleRecordSource`] — caller-filtered records, contradictions, sentinels, proof records.
//! 2. [`DecisionClock`] — deterministic clock (no ambient wall clock).
//! 3. [`CandidateSearch`] — deterministic span/candidate scoring (no ambient index or model fetch).
//! 4. [`CancellationToken`] — cooperative cancellation checked before and during evaluation.
//! 5. [`DigestProvider`] — deterministic content digesting (`blake3:v1:` / `blake3:`).
//! 6. [`ByteAccountant`] — deterministic byte-budget metering and enforcement.
//!
//! No type in this module accesses the filesystem, environment variables,
//! subprocesses, sockets, system time, or model registries.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use crate::memory::{ContradictionEdge, MemoryRecord, TrustClass};
use crate::proof::ProofRunRecord;
use crate::sentinel::MemorySentinelSpec;
use crate::wire::{ByteBudgetError, DecisionError};

/// Injected record and evidence source owned entirely by the caller.
///
/// The decision library never discovers ambient stores or reads host paths; it
/// evaluates only the slice supplied through this trait.
pub trait EligibleRecordSource {
    /// Records supplied by the caller. Any record not marked
    /// [`crate::memory::RecordEligibility::Eligible`] is stripped at admission
    /// before scoring, counting, explanation, or error formatting.
    fn records(&self) -> &[MemoryRecord];

    /// Optional explicit contradiction edges scoped to the same caller view.
    fn contradictions(&self) -> &[ContradictionEdge] {
        &[]
    }

    /// Optional memory sentinels associated with the caller view.
    fn sentinels(&self) -> &[MemorySentinelSpec] {
        &[]
    }

    /// Optional proof ledger records associated with the caller view.
    fn proof_records(&self) -> &[ProofRunRecord] {
        &[]
    }
}

/// Reference in-memory implementation of [`EligibleRecordSource`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InMemoryRecordSource {
    pub records: Vec<MemoryRecord>,
    #[serde(default)]
    pub contradictions: Vec<ContradictionEdge>,
    #[serde(default)]
    pub sentinels: Vec<MemorySentinelSpec>,
    #[serde(default)]
    pub proof_records: Vec<ProofRunRecord>,
}

impl InMemoryRecordSource {
    #[must_use]
    pub fn new(records: Vec<MemoryRecord>) -> Self {
        Self {
            records,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn with_contradictions(mut self, contradictions: Vec<ContradictionEdge>) -> Self {
        self.contradictions = contradictions;
        self
    }

    #[must_use]
    pub fn with_sentinels(mut self, sentinels: Vec<MemorySentinelSpec>) -> Self {
        self.sentinels = sentinels;
        self
    }

    #[must_use]
    pub fn with_proof_records(mut self, proof_records: Vec<ProofRunRecord>) -> Self {
        self.proof_records = proof_records;
        self
    }
}

impl EligibleRecordSource for InMemoryRecordSource {
    fn records(&self) -> &[MemoryRecord] {
        &self.records
    }

    fn contradictions(&self) -> &[ContradictionEdge] {
        &self.contradictions
    }

    fn sentinels(&self) -> &[MemorySentinelSpec] {
        &self.sentinels
    }

    fn proof_records(&self) -> &[ProofRunRecord] {
        &self.proof_records
    }
}

/// Injected deterministic clock.
pub trait DecisionClock {
    /// Current logical timestamp in whole UTC seconds since the Unix epoch.
    fn now_unix_secs(&self) -> i64;

    /// Canonical UTC RFC3339 representation (`YYYY-MM-DDTHH:MM:SSZ`) of the
    /// current logical timestamp.
    fn now_rfc3339(&self) -> String {
        format_unix_secs_rfc3339(self.now_unix_secs())
    }
}

/// Deterministic fixed clock for replay and testing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FixedClock {
    unix_secs: i64,
    rfc3339: String,
}

impl FixedClock {
    /// Construct a fixed clock from a Unix timestamp in seconds.
    #[must_use]
    pub fn from_unix_secs(unix_secs: i64) -> Self {
        Self {
            unix_secs,
            rfc3339: format_unix_secs_rfc3339(unix_secs),
        }
    }

    /// Parse a canonical UTC RFC3339 timestamp (`YYYY-MM-DDTHH:MM:SSZ` or
    /// `YYYY-MM-DDTHH:MM:SS.fffZ` / `+00:00`) into a [`FixedClock`].
    pub fn parse_rfc3339(raw: &str) -> Result<Self, DecisionError> {
        let unix_secs = parse_rfc3339_unix_secs(raw)?;
        Ok(Self {
            unix_secs,
            rfc3339: format_unix_secs_rfc3339(unix_secs),
        })
    }

    /// Return a new [`FixedClock`] shifted forward or backward by `delta_secs`.
    #[must_use]
    pub fn advance_secs(&self, delta_secs: i64) -> Self {
        Self::from_unix_secs(self.unix_secs.saturating_add(delta_secs))
    }
}

impl DecisionClock for FixedClock {
    fn now_unix_secs(&self) -> i64 {
        self.unix_secs
    }

    fn now_rfc3339(&self) -> String {
        self.rfc3339.clone()
    }
}

/// Injected candidate/span scoring port.
///
/// Allows host runtimes (e.g., an OS memory service with a pre-verified local
/// lexical or semantic scorer) to supply deterministic scoring while retaining
/// the portable library's exact admission, clustering, and extractiveness rules.
pub trait CandidateSearch {
    /// Score a single candidate span against sorted, deduplicated query terms.
    /// Must return a finite score in `0.0..=1.0`.
    fn score_span(
        &self,
        query_terms: &[String],
        span_text: &str,
        record_confidence: f32,
        trust_class: TrustClass,
    ) -> f32;

    /// True when semantic scoring is unavailable and weights are shifted to
    /// lexical overlap (matching `ee ask`'s `_semanticDegraded` contract).
    fn is_semantic_degraded(&self) -> bool {
        true
    }
}

/// Pure deterministic lexical span scorer matching `ee ask` (`ADR 0067`).
#[derive(Clone, Copy, Debug, Default)]
pub struct LexicalSpanSearch;

impl CandidateSearch for LexicalSpanSearch {
    fn score_span(
        &self,
        query_terms: &[String],
        span_text: &str,
        record_confidence: f32,
        trust_class: TrustClass,
    ) -> f32 {
        crate::ask::score_span_lexical(query_terms, span_text, record_confidence, trust_class)
    }

    fn is_semantic_degraded(&self) -> bool {
        true
    }
}

/// Injected cooperative cancellation port checked before and during every
/// decision stage.
pub trait CancellationToken {
    /// Returns `true` once cancellation has been requested.
    fn is_cancelled(&self) -> bool;

    /// Optional privacy-safe diagnostic reason supplied by the cancelling caller.
    fn reason(&self) -> Option<&str> {
        None
    }

    /// Check cancellation at a named decision stage.
    fn check(&self, stage: &str) -> Result<(), DecisionError> {
        if self.is_cancelled() {
            return Err(DecisionError::Cancelled {
                stage: stage.to_owned(),
                reason: self.reason().map(ToOwned::to_owned),
            });
        }
        Ok(())
    }
}

/// Reference non-cancelling token.
#[derive(Clone, Copy, Debug, Default)]
pub struct NeverCancelled;

impl CancellationToken for NeverCancelled {
    fn is_cancelled(&self) -> bool {
        false
    }
}

/// Atomic cooperative cancellation token for deterministic mid-flight testing
/// and host-controlled deadlines.
#[derive(Debug)]
pub struct FlagCancellationToken {
    cancelled: AtomicBool,
    reason: Option<String>,
}

impl FlagCancellationToken {
    #[must_use]
    pub fn new(cancelled: bool, reason: Option<String>) -> Self {
        Self {
            cancelled: AtomicBool::new(cancelled),
            reason,
        }
    }

    /// Trigger cancellation.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }
}

impl CancellationToken for FlagCancellationToken {
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    fn reason(&self) -> Option<&str> {
        self.reason.as_deref()
    }
}

/// Injected deterministic digest provider.
pub trait DigestProvider {
    /// Compute a versioned canonical digest (`blake3:v1:<64 hex>` by default).
    fn digest_v1(&self, bytes: &[u8]) -> String;

    /// Compute an unversioned canonical content digest (`blake3:<64 hex>` by default).
    fn digest_raw(&self, bytes: &[u8]) -> String;
}

/// Default pure-Rust BLAKE3 digest provider matching `ee` canonical digests.
#[derive(Clone, Copy, Debug, Default)]
pub struct Blake3Digester;

impl DigestProvider for Blake3Digester {
    fn digest_v1(&self, bytes: &[u8]) -> String {
        format!("blake3:v1:{}", blake3::hash(bytes).to_hex())
    }

    fn digest_raw(&self, bytes: &[u8]) -> String {
        format!("blake3:{}", blake3::hash(bytes).to_hex())
    }
}

/// Snapshot of deterministic byte accounting across categories.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ByteAccountingReport {
    pub budget_bytes: u64,
    pub consumed_bytes: u64,
    pub remaining_bytes: u64,
    pub charges_by_category: BTreeMap<String, u64>,
}

/// Injected deterministic byte-budget accountant.
pub trait ByteAccountant {
    fn budget_bytes(&self) -> u64;
    fn consumed_bytes(&self) -> u64;
    fn remaining_bytes(&self) -> u64 {
        self.budget_bytes().saturating_sub(self.consumed_bytes())
    }
    fn charge(&mut self, bytes: u64, category: &str) -> Result<(), ByteBudgetError>;
    fn report(&self) -> ByteAccountingReport;
}

/// Deterministic fixed byte budget accountant with per-category charge ledger.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FixedByteBudget {
    budget_bytes: u64,
    consumed_bytes: u64,
    charges_by_category: BTreeMap<String, u64>,
}

impl FixedByteBudget {
    #[must_use]
    pub fn new(budget_bytes: u64) -> Self {
        Self {
            budget_bytes,
            consumed_bytes: 0,
            charges_by_category: BTreeMap::new(),
        }
    }

    /// Generous default budget (1 MiB) for callers that do not impose a tighter cap.
    #[must_use]
    pub fn default_1mib() -> Self {
        Self::new(1024 * 1024)
    }
}

impl ByteAccountant for FixedByteBudget {
    fn budget_bytes(&self) -> u64 {
        self.budget_bytes
    }

    fn consumed_bytes(&self) -> u64 {
        self.consumed_bytes
    }

    fn charge(&mut self, bytes: u64, category: &str) -> Result<(), ByteBudgetError> {
        let Some(next) = self.consumed_bytes.checked_add(bytes) else {
            return Err(ByteBudgetError {
                category: category.to_owned(),
                requested_bytes: bytes,
                consumed_bytes: self.consumed_bytes,
                budget_bytes: self.budget_bytes,
            });
        };
        if next > self.budget_bytes {
            return Err(ByteBudgetError {
                category: category.to_owned(),
                requested_bytes: bytes,
                consumed_bytes: self.consumed_bytes,
                budget_bytes: self.budget_bytes,
            });
        }
        self.consumed_bytes = next;
        *self
            .charges_by_category
            .entry(category.to_owned())
            .or_insert(0) += bytes;
        Ok(())
    }

    fn report(&self) -> ByteAccountingReport {
        ByteAccountingReport {
            budget_bytes: self.budget_bytes,
            consumed_bytes: self.consumed_bytes,
            remaining_bytes: self.remaining_bytes(),
            charges_by_category: self.charges_by_category.clone(),
        }
    }
}

/// Pure civil-time RFC3339 parser (`YYYY-MM-DDTHH:MM:SS[.<frac>](Z|+00:00|-00:00|±HH:MM)`),
/// requiring zero external datetime crates or ambient timezone databases.
pub fn parse_rfc3339_unix_secs(raw: &str) -> Result<i64, DecisionError> {
    let trimmed = raw.trim();
    let invalid = || DecisionError::InvalidInput {
        message: format!("invalid RFC3339 UTC timestamp `{trimmed}`"),
    };
    if trimmed.len() < 20 {
        return Err(invalid());
    }
    let bytes = trimmed.as_bytes();
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't' | b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return Err(invalid());
    }
    let year: i64 = trimmed[0..4].parse().map_err(|_| invalid())?;
    let month: u32 = trimmed[5..7].parse().map_err(|_| invalid())?;
    let day: u32 = trimmed[8..10].parse().map_err(|_| invalid())?;
    let hour: u32 = trimmed[11..13].parse().map_err(|_| invalid())?;
    let minute: u32 = trimmed[14..16].parse().map_err(|_| invalid())?;
    let second: u32 = trimmed[17..19].parse().map_err(|_| invalid())?;

    if !(1..=12).contains(&month)
        || !(1..=days_in_month(year, month)).contains(&day)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return Err(invalid());
    }

    let mut tz_part = &trimmed[19..];
    if let Some(after_dot) = tz_part.strip_prefix('.') {
        let digits_len = after_dot.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits_len == 0 {
            return Err(invalid());
        }
        tz_part = &after_dot[digits_len..];
    }

    let offset_secs: i64 = if tz_part == "Z" || tz_part == "z" {
        0
    } else if tz_part.len() == 6
        && matches!(tz_part.as_bytes()[0], b'+' | b'-')
        && tz_part.as_bytes()[3] == b':'
    {
        let sign: i64 = if tz_part.as_bytes()[0] == b'-' { -1 } else { 1 };
        let oh: i64 = tz_part[1..3].parse().map_err(|_| invalid())?;
        let om: i64 = tz_part[4..6].parse().map_err(|_| invalid())?;
        if oh > 23 || om > 59 {
            return Err(invalid());
        }
        sign * (oh * 3600 + om * 60)
    } else {
        return Err(invalid());
    };

    let days = days_from_civil(year, month, day);
    let secs = days
        .checked_mul(86_400)
        .and_then(|d| {
            d.checked_add(i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second))
        })
        .and_then(|s| s.checked_sub(offset_secs))
        .ok_or_else(invalid)?;
    Ok(secs)
}

/// Format Unix epoch seconds as canonical UTC RFC3339 (`YYYY-MM-DDTHH:MM:SSZ`).
#[must_use]
pub fn format_unix_secs_rfc3339(unix_secs: i64) -> String {
    let days = unix_secs.div_euclid(86_400);
    let secs_of_day = unix_secs.rem_euclid(86_400);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

// Howard Hinnant's civil-from-days / days-from-civil algorithm (public domain).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(month);
    let d = i64::from(day);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32, d as u32)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn rfc3339_roundtrip_covers_epoch_leap_days_and_offsets() {
        assert_eq!(parse_rfc3339_unix_secs("1970-01-01T00:00:00Z").unwrap(), 0);
        assert_eq!(format_unix_secs_rfc3339(0), "1970-01-01T00:00:00Z");

        let leap = parse_rfc3339_unix_secs("2024-02-29T23:59:59Z").unwrap();
        assert_eq!(format_unix_secs_rfc3339(leap), "2024-02-29T23:59:59Z");
        assert_eq!(format_unix_secs_rfc3339(leap + 1), "2024-03-01T00:00:00Z");

        let utc = parse_rfc3339_unix_secs("2027-06-15T12:00:00Z").unwrap();
        let plus_two = parse_rfc3339_unix_secs("2027-06-15T14:00:00+02:00").unwrap();
        let minus_five = parse_rfc3339_unix_secs("2027-06-15T07:00:00-05:00").unwrap();
        assert_eq!(utc, plus_two);
        assert_eq!(utc, minus_five);

        assert!(parse_rfc3339_unix_secs("2025-02-29T00:00:00Z").is_err());
        assert!(parse_rfc3339_unix_secs("not-a-timestamp").is_err());
    }

    #[test]
    fn fixed_byte_budget_accounts_by_category_and_rejects_overflow() {
        let mut budget = FixedByteBudget::new(64);
        budget.charge(20, "records").unwrap();
        budget.charge(44, "delta").unwrap();
        assert_eq!(budget.consumed_bytes(), 64);
        assert_eq!(budget.remaining_bytes(), 0);
        let err = budget.charge(1, "overflow").unwrap_err();
        assert_eq!(err.category, "overflow");
        assert_eq!(err.requested_bytes, 1);
        assert_eq!(err.consumed_bytes, 64);
        assert_eq!(err.budget_bytes, 64);
        let report = budget.report();
        assert_eq!(report.charges_by_category.get("records"), Some(&20));
        assert_eq!(report.charges_by_category.get("delta"), Some(&44));
    }
}
