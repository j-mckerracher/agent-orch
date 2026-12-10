//! SQLite persistence and window summaries for per-session AI usage receipts
//! (M7-06, migration 0020).
//!
//! A receipt is one provider observation. `NULL` figures are unknown and are
//! never aggregated as zero: a total is `None` unless at least one receipt in
//! scope carried that figure. Receipts are keyed by
//! `(task, session, source, receipt_key)`, so replaying an observation is a
//! no-op and a strictly newer `reported_at_ms` replaces the earlier values
//! (late-arriving reconcile). An equal or older observation never overwrites.
//! A receipt is attributed to the window containing its `window_end_ms`, not
//! to the moment it was stored, so a late receipt lands in the right day.
//!
//! Session start is the `session.created` durable event. Sessions created
//! before that event existed (stamped only by migration 0006's snapshot) have
//! no start time and are excluded from coverage counts. Their receipts, if any,
//! are still summed by `window_end_ms`.
//!
//! Chat-turn receipts (`conversation_usage_receipts`) are summed with the task
//! receipts, under the provider stored on the receipt. Each turn counts as one
//! session, attributed by `reported_at_ms`. A receipt whose turn was gone before
//! its provider was stored is summed under `unknown`, never dropped.
//!
//! # Estimated cost (M7-26)
//!
//! A provider-reported receipt that has tokens but no cost (Codex always) is
//! priced at summary time from the native table in `usage_prices`. The result
//! is added to the `estimated` figures only; the stored receipt is not touched
//! and nothing is written. A session is estimated only if every cost-less
//! token receipt of it in the window can be priced; otherwise its estimate is
//! unknown, not a partial sum. A session that already has a stored `estimated`
//! cost receipt is not estimated again. Reported costs are never replaced.
//!
//! Updated: 2026-12-03T18:00:00+00:00.

use std::collections::{BTreeMap, BTreeSet};
use std::io;

use sqlx::Row;

use crate::usage_prices::{estimate_cost_nanos, TokenCounts, PRICE_TABLE_CURRENCY};
use crate::{SqliteStore, StoreError};

const MAX_RECEIPT_KEY_BYTES: usize = 128;
/// Longest model name kept. Provider text beyond this is cut on a character
/// boundary rather than rejected, so an odd name never drops the figures.
const MAX_MODEL_BYTES: usize = 128;

fn truncate_model(model: String) -> String {
    if model.len() <= MAX_MODEL_BYTES {
        return model;
    }
    let mut end = MAX_MODEL_BYTES;
    while !model.is_char_boundary(end) {
        end -= 1;
    }
    model[..end].to_owned()
}

/// Who produced a receipt's figures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum UsageSource {
    /// The provider or its CLI stated the figures.
    ProviderReported,
    /// The daemon derived the figures. Kept apart from reported ones.
    Estimated,
}

impl UsageSource {
    fn as_str(self) -> &'static str {
        match self {
            Self::ProviderReported => "provider_reported",
            Self::Estimated => "estimated",
        }
    }

    fn from_column(value: &str) -> Self {
        if value == "estimated" {
            Self::Estimated
        } else {
            Self::ProviderReported
        }
    }
}

/// One observation to persist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageReceipt {
    pub task_id: String,
    pub session_id: String,
    pub source: UsageSource,
    /// Stable within `(task, session, source)`; 1 to 128 bytes.
    pub receipt_key: String,
    pub window_start_ms: u64,
    /// Attribution time, Unix milliseconds.
    pub window_end_ms: u64,
    /// When the daemon observed it; orders revisions of the same key.
    pub reported_at_ms: u64,
    pub input_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    /// Nano-units and ISO-style currency code, both or neither.
    pub cost: Option<(u64, String)>,
    /// Provider text; stored cut to `MAX_MODEL_BYTES`.
    pub model: Option<String>,
    /// Claude Code turn call telemetry; see `UsageReport`. `None` is unknown, never zero.
    pub api_calls: Option<u64>,
    pub first_prompt_tokens: Option<u64>,
    pub peak_prompt_tokens: Option<u64>,
}

/// What `record_usage_receipt` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiptOutcome {
    Inserted,
    /// A strictly newer observation replaced different values.
    Replaced,
    /// Identical, equal-age, or older: the stored receipt is unchanged.
    Unchanged,
}

/// Summed figures for one source. `None` is unknown, never zero.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsageFigures {
    pub input_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    /// Nano-units per currency. Currencies are never summed together.
    pub costs: BTreeMap<String, u128>,
}

fn add_known(total: &mut Option<u64>, value: Option<u64>) {
    if let Some(value) = value {
        *total = Some(total.unwrap_or(0).saturating_add(value));
    }
}

impl UsageFigures {
    fn add(&mut self, row: &ReceiptRow) {
        add_known(&mut self.input_tokens, row.input_tokens);
        add_known(&mut self.cache_read_tokens, row.cache_read_tokens);
        add_known(&mut self.cache_write_tokens, row.cache_write_tokens);
        add_known(&mut self.output_tokens, row.output_tokens);
        add_known(&mut self.reasoning_tokens, row.reasoning_tokens);
        if let Some((nanos, currency)) = &row.cost {
            *self.costs.entry(currency.clone()).or_insert(0) += u128::from(*nanos);
        }
    }

    fn merge(&mut self, other: &Self) {
        add_known(&mut self.input_tokens, other.input_tokens);
        add_known(&mut self.cache_read_tokens, other.cache_read_tokens);
        add_known(&mut self.cache_write_tokens, other.cache_write_tokens);
        add_known(&mut self.output_tokens, other.output_tokens);
        add_known(&mut self.reasoning_tokens, other.reasoning_tokens);
        for (currency, nanos) in &other.costs {
            *self.costs.entry(currency.clone()).or_insert(0) += nanos;
        }
    }
}

/// Sessions whose every provider receipt reports each token metric.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MetricSessions {
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
}

/// One provider's (or the grand) usage over a window.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsageBucket {
    /// Sessions that started in the window or have a receipt in it.
    pub sessions: u64,
    /// Of those, sessions with at least one receipt carrying a token count.
    pub sessions_with_tokens: u64,
    /// Of those, sessions whose every provider receipt reports the metric.
    pub reported_sessions: MetricSessions,
    /// Of those, sessions with at least one receipt carrying a cost.
    pub sessions_with_cost: u64,
    /// Sessions with a cost-less token receipt, the ones an estimate can fill.
    pub sessions_needing_estimate: u64,
    /// Sessions with an estimated cost (native table or stored estimate).
    pub sessions_with_estimated_cost: u64,
    /// Sessions with a reported or an estimated cost.
    pub sessions_with_known_cost: u64,
    pub reported: UsageFigures,
    pub estimated: UsageFigures,
}

/// Usage for one provider (`sessions.adapter`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderUsage {
    pub provider: String,
    pub bucket: UsageBucket,
}

/// Usage over `[start_ms, end_ms)`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsageWindowSummary {
    pub totals: UsageBucket,
    /// Providers that had a session or receipt in the window, sorted by name.
    pub providers: Vec<ProviderUsage>,
}

struct ReceiptRow {
    adapter: String,
    task_id: String,
    session_id: String,
    source: UsageSource,
    input_tokens: Option<u64>,
    cache_read_tokens: Option<u64>,
    cache_write_tokens: Option<u64>,
    output_tokens: Option<u64>,
    reasoning_tokens: Option<u64>,
    cost: Option<(u64, String)>,
    model: Option<String>,
}

impl ReceiptRow {
    fn token_counts(&self) -> TokenCounts {
        TokenCounts {
            input: self.input_tokens,
            cache_read: self.cache_read_tokens,
            cache_write: self.cache_write_tokens,
            output: self.output_tokens,
        }
    }

    fn has_tokens(&self) -> bool {
        [
            self.input_tokens,
            self.cache_read_tokens,
            self.cache_write_tokens,
            self.output_tokens,
            self.reasoning_tokens,
        ]
        .iter()
        .any(Option::is_some)
    }
}

/// Per session: whether every provider receipt in the window reports each
/// metric. One receipt without a count, a cost-only receipt included, makes
/// the summed count a lower bound, so the session is not covered for that metric.
struct MetricCoverage {
    input: bool,
    cache_read: bool,
    cache_write: bool,
    output: bool,
}

impl MetricCoverage {
    const ALL: Self = Self {
        input: true,
        cache_read: true,
        cache_write: true,
        output: true,
    };

    fn observe(&mut self, row: &ReceiptRow) {
        self.input &= row.input_tokens.is_some();
        self.cache_read &= row.cache_read_tokens.is_some();
        self.cache_write &= row.cache_write_tokens.is_some();
        self.output &= row.output_tokens.is_some();
    }
}

#[derive(Default)]
struct ProviderAccumulator {
    sessions: BTreeSet<(String, String)>,
    with_tokens: BTreeSet<(String, String)>,
    coverage: BTreeMap<(String, String), MetricCoverage>,
    with_cost: BTreeSet<(String, String)>,
    /// Sessions with a stored estimate; they are not estimated again.
    with_stored_estimate: BTreeSet<(String, String)>,
    /// Per session: summed native estimate in nano-USD, `None` once any of
    /// its cost-less token receipts could not be priced.
    native: BTreeMap<(String, String), Option<u128>>,
    reported: UsageFigures,
    estimated: UsageFigures,
}

impl ProviderAccumulator {
    /// Sessions whose every provider receipt reports the metric.
    fn covered(&self, metric: impl Fn(&MetricCoverage) -> bool) -> u64 {
        self.coverage
            .values()
            .filter(|coverage| metric(coverage))
            .count() as u64
    }

    /// Fold the native estimates into the estimated figures.
    fn settle_native_estimates(&mut self) -> BTreeSet<(String, String)> {
        let mut estimated_sessions = self.with_stored_estimate.clone();
        for (key, nanos) in &self.native {
            if let (Some(nanos), false) = (nanos, self.with_stored_estimate.contains(key)) {
                *self
                    .estimated
                    .costs
                    .entry(PRICE_TABLE_CURRENCY.to_owned())
                    .or_insert(0) += nanos;
                estimated_sessions.insert(key.clone());
            }
        }
        estimated_sessions
    }
}

fn invalid(detail: &'static str) -> StoreError {
    StoreError::Io(io::Error::new(io::ErrorKind::InvalidInput, detail))
}

fn to_i64(value: u64) -> Result<i64, StoreError> {
    i64::try_from(value).map_err(|_| invalid("usage figure exceeds the storable range"))
}

fn optional_i64(value: Option<u64>) -> Result<Option<i64>, StoreError> {
    value.map(to_i64).transpose()
}

fn optional_u64(row: &sqlx::sqlite::SqliteRow, column: &str) -> Result<Option<u64>, StoreError> {
    Ok(row
        .try_get::<Option<i64>, _>(column)?
        .and_then(|value| u64::try_from(value).ok()))
}

fn validate(receipt: &UsageReceipt) -> Result<(), StoreError> {
    if receipt.task_id.is_empty() || receipt.session_id.is_empty() {
        return Err(invalid("usage receipt needs a task and session id"));
    }
    if receipt.receipt_key.is_empty() || receipt.receipt_key.len() > MAX_RECEIPT_KEY_BYTES {
        return Err(invalid("usage receipt key must be 1 to 128 bytes"));
    }
    if receipt.window_end_ms < receipt.window_start_ms {
        return Err(invalid("usage receipt window ends before it starts"));
    }
    if let Some((_, currency)) = &receipt.cost {
        if !(3..=8).contains(&currency.len()) {
            return Err(invalid("usage receipt currency must be 3 to 8 bytes"));
        }
    }
    Ok(())
}

impl SqliteStore {
    /// Persist one usage observation idempotently. See the module docs for the
    /// replacement rule. Fails with `NoSession` for an unknown session.
    pub fn record_usage_receipt(
        &self,
        receipt: &UsageReceipt,
    ) -> Result<ReceiptOutcome, StoreError> {
        validate(receipt)?;
        let mut receipt = receipt.clone();
        receipt.model = receipt.model.take().map(truncate_model);
        let window_start = to_i64(receipt.window_start_ms)?;
        let window_end = to_i64(receipt.window_end_ms)?;
        let reported_at = to_i64(receipt.reported_at_ms)?;
        let input = optional_i64(receipt.input_tokens)?;
        let cache_read = optional_i64(receipt.cache_read_tokens)?;
        let cache_write = optional_i64(receipt.cache_write_tokens)?;
        let output = optional_i64(receipt.output_tokens)?;
        let reasoning = optional_i64(receipt.reasoning_tokens)?;
        let api_calls = optional_i64(receipt.api_calls)?;
        let first_prompt_tokens = optional_i64(receipt.first_prompt_tokens)?;
        let peak_prompt_tokens = optional_i64(receipt.peak_prompt_tokens)?;
        let (cost_nanos, currency) = match &receipt.cost {
            Some((nanos, currency)) => (Some(to_i64(*nanos)?), Some(currency.clone())),
            None => (None, None),
        };
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let session_exists = sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM sessions WHERE task_id = ? AND id = ?",
            )
            .bind(&receipt.task_id)
            .bind(&receipt.session_id)
            .fetch_one(&mut *transaction)
            .await?;
            if session_exists == 0 {
                return Err(StoreError::NoSession {
                    session_id: receipt.session_id,
                    task_id: receipt.task_id,
                });
            }
            let existing = sqlx::query(
                "SELECT sequence, reported_at_ms FROM usage_receipts WHERE task_id = ? AND session_id = ? AND source = ? AND receipt_key = ?",
            )
            .bind(&receipt.task_id)
            .bind(&receipt.session_id)
            .bind(receipt.source.as_str())
            .bind(&receipt.receipt_key)
            .fetch_optional(&mut *transaction)
            .await?;
            let outcome = match existing {
                None => {
                    sqlx::query(
                        "INSERT INTO usage_receipts (task_id, session_id, source, receipt_key, window_start_ms, window_end_ms, reported_at_ms, input_tokens, cache_read_tokens, cache_write_tokens, output_tokens, reasoning_tokens, cost_nanos, currency, model, api_calls, first_prompt_tokens, peak_prompt_tokens) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                    )
                    .bind(&receipt.task_id)
                    .bind(&receipt.session_id)
                    .bind(receipt.source.as_str())
                    .bind(&receipt.receipt_key)
                    .bind(window_start)
                    .bind(window_end)
                    .bind(reported_at)
                    .bind(input)
                    .bind(cache_read)
                    .bind(cache_write)
                    .bind(output)
                    .bind(reasoning)
                    .bind(cost_nanos)
                    .bind(&currency)
                    .bind(&receipt.model)
                    .bind(api_calls)
                    .bind(first_prompt_tokens)
                    .bind(peak_prompt_tokens)
                    .execute(&mut *transaction)
                    .await?;
                    ReceiptOutcome::Inserted
                }
                Some(row) if row.try_get::<i64, _>("reported_at_ms")? < reported_at => {
                    let updated = sqlx::query(
                        "UPDATE usage_receipts SET window_start_ms = ?, window_end_ms = ?, reported_at_ms = ?, input_tokens = ?, cache_read_tokens = ?, cache_write_tokens = ?, output_tokens = ?, reasoning_tokens = ?, cost_nanos = ?, currency = ?, model = ?, api_calls = ?, first_prompt_tokens = ?, peak_prompt_tokens = ? WHERE sequence = ? AND (window_start_ms, window_end_ms, input_tokens, cache_read_tokens, cache_write_tokens, output_tokens, reasoning_tokens, cost_nanos, currency, model, api_calls, first_prompt_tokens, peak_prompt_tokens) IS NOT (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                    )
                    .bind(window_start)
                    .bind(window_end)
                    .bind(reported_at)
                    .bind(input)
                    .bind(cache_read)
                    .bind(cache_write)
                    .bind(output)
                    .bind(reasoning)
                    .bind(cost_nanos)
                    .bind(&currency)
                    .bind(&receipt.model)
                    .bind(api_calls)
                    .bind(first_prompt_tokens)
                    .bind(peak_prompt_tokens)
                    .bind(row.try_get::<i64, _>("sequence")?)
                    .bind(window_start)
                    .bind(window_end)
                    .bind(input)
                    .bind(cache_read)
                    .bind(cache_write)
                    .bind(output)
                    .bind(reasoning)
                    .bind(cost_nanos)
                    .bind(&currency)
                    .bind(&receipt.model)
                    .bind(api_calls)
                    .bind(first_prompt_tokens)
                    .bind(peak_prompt_tokens)
                    .execute(&mut *transaction)
                    .await?
                    .rows_affected();
                    if updated == 0 {
                        ReceiptOutcome::Unchanged
                    } else {
                        ReceiptOutcome::Replaced
                    }
                }
                Some(_) => ReceiptOutcome::Unchanged,
            };
            transaction.commit().await?;
            Ok(outcome)
        })
    }

    /// Every provider-reported receipt of one task, oldest observation first.
    /// Estimated receipts are left out: they are not a provider report.
    pub fn usage_receipts_for_task(&self, task_id: &str) -> Result<Vec<UsageReceipt>, StoreError> {
        let task_id = task_id.to_owned();
        self.call_read(move |pool| async move {
            let rows = sqlx::query(
                "SELECT session_id, receipt_key, window_start_ms, window_end_ms, reported_at_ms, input_tokens, cache_read_tokens, cache_write_tokens, output_tokens, reasoning_tokens, cost_nanos, currency, model, api_calls, first_prompt_tokens, peak_prompt_tokens FROM usage_receipts WHERE task_id = ? AND source = 'provider_reported' ORDER BY reported_at_ms, sequence",
            )
            .bind(&task_id)
            .fetch_all(&pool)
            .await?;
            rows.iter()
                .map(|row| {
                    let cost = match (
                        optional_u64(row, "cost_nanos")?,
                        row.try_get::<Option<String>, _>("currency")?,
                    ) {
                        (Some(nanos), Some(currency)) => Some((nanos, currency)),
                        _ => None,
                    };
                    Ok(UsageReceipt {
                        task_id: task_id.clone(),
                        session_id: row.try_get("session_id")?,
                        source: UsageSource::ProviderReported,
                        receipt_key: row.try_get("receipt_key")?,
                        window_start_ms: optional_u64(row, "window_start_ms")?.unwrap_or(0),
                        window_end_ms: optional_u64(row, "window_end_ms")?.unwrap_or(0),
                        reported_at_ms: optional_u64(row, "reported_at_ms")?.unwrap_or(0),
                        input_tokens: optional_u64(row, "input_tokens")?,
                        cache_read_tokens: optional_u64(row, "cache_read_tokens")?,
                        cache_write_tokens: optional_u64(row, "cache_write_tokens")?,
                        output_tokens: optional_u64(row, "output_tokens")?,
                        reasoning_tokens: optional_u64(row, "reasoning_tokens")?,
                        cost,
                        model: row.try_get("model")?,
                        api_calls: optional_u64(row, "api_calls")?,
                        first_prompt_tokens: optional_u64(row, "first_prompt_tokens")?,
                        peak_prompt_tokens: optional_u64(row, "peak_prompt_tokens")?,
                    })
                })
                .collect()
        })
    }

    /// Summarize usage over `[start_ms, end_ms)` by provider.
    ///
    /// Task receipts are selected by `window_end_ms`. Coverage counts sessions that
    /// started in the window (via their `session.created` event) plus sessions
    /// that have a receipt in it. Chat turns count as sessions of their provider
    /// once they have a receipt, selected by `reported_at_ms`; a turn is not
    /// counted from its start, because many end before an agent runs.
    pub fn usage_window_summary(
        &self,
        start_ms: u64,
        end_ms: u64,
    ) -> Result<UsageWindowSummary, StoreError> {
        if end_ms <= start_ms {
            return Err(invalid("usage window must end after it starts"));
        }
        let start = to_i64(start_ms)?;
        let end = to_i64(end_ms)?;
        self.call_read(move |pool| async move {
            let started = sqlx::query(
                "SELECT s.adapter AS adapter, s.task_id AS task_id, s.id AS session_id FROM sessions s JOIN durable_events e ON e.task_id = s.task_id AND e.session_id = s.id AND e.kind = 'session.created' WHERE CAST(strftime('%s', e.created_at) AS INTEGER) * 1000 >= ? AND CAST(strftime('%s', e.created_at) AS INTEGER) * 1000 < ?",
            )
            .bind(start)
            .bind(end)
            .fetch_all(&pool)
            .await?;
            let receipts = sqlx::query(
                "SELECT s.adapter AS adapter, r.task_id AS task_id, r.session_id AS session_id, r.source AS source, r.input_tokens AS input_tokens, r.cache_read_tokens AS cache_read_tokens, r.cache_write_tokens AS cache_write_tokens, r.output_tokens AS output_tokens, r.reasoning_tokens AS reasoning_tokens, r.cost_nanos AS cost_nanos, r.currency AS currency, r.model AS model FROM usage_receipts r JOIN sessions s ON s.task_id = r.task_id AND s.id = r.session_id WHERE r.window_end_ms >= ? AND r.window_end_ms < ? \
                 UNION ALL \
                 SELECT COALESCE(c.provider, 'unknown'), c.conversation_id, c.turn_id, 'provider_reported', c.input_tokens, c.cache_read_tokens, c.cache_write_tokens, c.output_tokens, c.reasoning_tokens, c.cost_nanos, c.currency, c.model FROM conversation_usage_receipts c WHERE c.reported_at_ms >= ? AND c.reported_at_ms < ?",
            )
            .bind(start)
            .bind(end)
            .bind(start)
            .bind(end)
            .fetch_all(&pool)
            .await?;

            let mut providers: BTreeMap<String, ProviderAccumulator> = BTreeMap::new();
            for row in started {
                providers
                    .entry(row.try_get("adapter")?)
                    .or_default()
                    .sessions
                    .insert((row.try_get("task_id")?, row.try_get("session_id")?));
            }
            for row in receipts {
                let cost = match (
                    optional_u64(&row, "cost_nanos")?,
                    row.try_get::<Option<String>, _>("currency")?,
                ) {
                    (Some(nanos), Some(currency)) => Some((nanos, currency)),
                    _ => None,
                };
                let parsed = ReceiptRow {
                    adapter: row.try_get("adapter")?,
                    task_id: row.try_get("task_id")?,
                    session_id: row.try_get("session_id")?,
                    source: UsageSource::from_column(&row.try_get::<String, _>("source")?),
                    input_tokens: optional_u64(&row, "input_tokens")?,
                    cache_read_tokens: optional_u64(&row, "cache_read_tokens")?,
                    cache_write_tokens: optional_u64(&row, "cache_write_tokens")?,
                    output_tokens: optional_u64(&row, "output_tokens")?,
                    reasoning_tokens: optional_u64(&row, "reasoning_tokens")?,
                    cost,
                    model: row.try_get("model")?,
                };
                let key = (parsed.task_id.clone(), parsed.session_id.clone());
                let provider = providers.entry(parsed.adapter.clone()).or_default();
                provider.sessions.insert(key.clone());
                if parsed.has_tokens() {
                    provider.with_tokens.insert(key.clone());
                }
                if parsed.cost.is_some() {
                    provider.with_cost.insert(key.clone());
                }
                match parsed.source {
                    UsageSource::ProviderReported => {
                        provider.reported.add(&parsed);
                        provider
                            .coverage
                            .entry(key.clone())
                            .or_insert(MetricCoverage::ALL)
                            .observe(&parsed);
                        if parsed.cost.is_none() && parsed.has_tokens() {
                            let nanos =
                                estimate_cost_nanos(parsed.model.as_deref(), &parsed.token_counts())
                                    .map(u128::from);
                            let session = provider.native.entry(key).or_insert(Some(0));
                            *session = session.zip(nanos).map(|(sum, add)| sum + add);
                        }
                    }
                    UsageSource::Estimated => {
                        provider.estimated.add(&parsed);
                        if parsed.cost.is_some() {
                            provider.with_stored_estimate.insert(key);
                        }
                    }
                }
            }

            let mut summary = UsageWindowSummary::default();
            for (provider, mut accumulator) in providers {
                let needing = accumulator.native.len() as u64;
                let estimated_sessions = accumulator.settle_native_estimates();
                let known = accumulator
                    .with_cost
                    .union(&estimated_sessions)
                    .count() as u64;
                let bucket = UsageBucket {
                    sessions: accumulator.sessions.len() as u64,
                    sessions_with_tokens: accumulator.with_tokens.len() as u64,
                    reported_sessions: MetricSessions {
                        input_tokens: accumulator.covered(|coverage| coverage.input),
                        cache_read_tokens: accumulator.covered(|coverage| coverage.cache_read),
                        cache_write_tokens: accumulator.covered(|coverage| coverage.cache_write),
                        output_tokens: accumulator.covered(|coverage| coverage.output),
                    },
                    sessions_with_cost: accumulator.with_cost.len() as u64,
                    sessions_needing_estimate: needing,
                    sessions_with_estimated_cost: estimated_sessions.len() as u64,
                    sessions_with_known_cost: known,
                    reported: accumulator.reported,
                    estimated: accumulator.estimated,
                };
                summary.totals.sessions += bucket.sessions;
                summary.totals.sessions_with_tokens += bucket.sessions_with_tokens;
                summary.totals.sessions_with_cost += bucket.sessions_with_cost;
                summary.totals.sessions_needing_estimate += bucket.sessions_needing_estimate;
                summary.totals.sessions_with_estimated_cost += bucket.sessions_with_estimated_cost;
                summary.totals.sessions_with_known_cost += bucket.sessions_with_known_cost;
                summary.totals.reported.merge(&bucket.reported);
                summary.totals.estimated.merge(&bucket.estimated);
                summary.providers.push(ProviderUsage { provider, bucket });
            }
            Ok(summary)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Store;
    use orchestrator_core::contract::{
        AutonomyPolicy, DeliveryPolicy, TaskContract, TaskKind, VerificationPolicy,
    };
    use orchestrator_core::records::Project;
    use orchestrator_core::task::{Attempt, AttemptState, Session, SessionState, TaskEvent};

    const DAY_START: u64 = 1_767_312_000_000;
    const DAY_END: u64 = 1_767_398_400_000;
    const NOON: u64 = DAY_START + 12 * 3_600_000;

    fn store_with_sessions(path: &std::path::Path) -> SqliteStore {
        let store = SqliteStore::new(path).unwrap();
        store
            .register_project(&Project {
                id: "p".into(),
                root_path: "/repo".into(),
                settings: serde_json::json!({}),
            })
            .unwrap();
        let contract = TaskContract {
            cloud_overflow: None,
            id: "t1".into(),
            project_id: "p".into(),
            parent_id: None,
            objective: "x".into(),
            kind: TaskKind::Implement,
            agent: "codex".into(),
            dependencies: Vec::new(),
            verification: VerificationPolicy::Commands {
                commands: vec![vec!["true".into()]],
            },
            delivery: DeliveryPolicy::LocalReview,
            autonomy: AutonomyPolicy::WorkspaceWrites,
            max_retries: 1,
            max_repairs: 1,
            model_selection: None,
            permission: Default::default(),
            work_item: None,
            execution_target: Some(orchestrator_core::contract::ExecutionTarget::Local),
            title: None,
        };
        store
            .create(&contract, &crate::test_assignment(&contract))
            .unwrap();
        store.transition("t1", TaskEvent::Admit).unwrap();
        store
            .add_attempt(
                "t1",
                &Attempt {
                    id: "a1".into(),
                    task_id: "t1".into(),
                    attempt_number: 1,
                    state: AttemptState::Pending,
                    failure_reason: None,
                    summary: None,
                    changed_files: None,
                },
            )
            .unwrap();
        for (id, adapter) in [
            ("s-codex", "codex"),
            ("s-claude", "claude-code"),
            ("s-pi", "pi"),
        ] {
            store
                .add_session(
                    "t1",
                    &Session {
                        id: id.into(),
                        attempt_id: "a1".into(),
                        adapter: adapter.into(),
                        state: SessionState::Spawning,
                    },
                )
                .unwrap();
        }
        // Pin every session start inside the test day.
        store
            .call(|pool| async move {
                sqlx::query("UPDATE durable_events SET created_at = '2026-01-02 03:04:05' WHERE kind = 'session.created'")
                    .execute(&pool)
                    .await?;
                Ok(())
            })
            .unwrap();
        store
    }

    fn receipt(session: &str, key: &str, end: u64, reported_at: u64) -> UsageReceipt {
        UsageReceipt {
            task_id: "t1".into(),
            session_id: session.into(),
            source: UsageSource::ProviderReported,
            receipt_key: key.into(),
            window_start_ms: end - 1000,
            window_end_ms: end,
            reported_at_ms: reported_at,
            input_tokens: Some(10),
            cache_read_tokens: None,
            cache_write_tokens: None,
            output_tokens: Some(5),
            reasoning_tokens: None,
            cost: None,
            model: None,
            api_calls: None,
            first_prompt_tokens: None,
            peak_prompt_tokens: None,
        }
    }

    fn provider<'a>(summary: &'a UsageWindowSummary, name: &str) -> &'a UsageBucket {
        &summary
            .providers
            .iter()
            .find(|entry| entry.provider == name)
            .unwrap()
            .bucket
    }

    #[test]
    fn receipts_are_idempotent_and_only_newer_observations_replace() {
        let directory = tempfile::tempdir().unwrap();
        let store = store_with_sessions(&directory.path().join("s.sqlite"));
        let first = receipt("s-codex", "turn.completed:1", NOON, 100);
        assert_eq!(
            store.record_usage_receipt(&first).unwrap(),
            ReceiptOutcome::Inserted
        );
        assert_eq!(
            store.record_usage_receipt(&first).unwrap(),
            ReceiptOutcome::Unchanged
        );

        let mut older = first.clone();
        older.reported_at_ms = 50;
        older.input_tokens = Some(999);
        assert_eq!(
            store.record_usage_receipt(&older).unwrap(),
            ReceiptOutcome::Unchanged
        );
        let mut tie = first.clone();
        tie.input_tokens = Some(999);
        assert_eq!(
            store.record_usage_receipt(&tie).unwrap(),
            ReceiptOutcome::Unchanged
        );

        let mut newer = first.clone();
        newer.reported_at_ms = 200;
        newer.input_tokens = Some(11);
        assert_eq!(
            store.record_usage_receipt(&newer).unwrap(),
            ReceiptOutcome::Replaced
        );
        newer.reported_at_ms = 300;
        assert_eq!(
            store.record_usage_receipt(&newer).unwrap(),
            ReceiptOutcome::Unchanged
        );

        let summary = store.usage_window_summary(DAY_START, DAY_END).unwrap();
        let codex = provider(&summary, "codex");
        assert_eq!(
            codex.reported.input_tokens,
            Some(11),
            "one receipt, latest values"
        );
        assert_eq!(codex.reported.output_tokens, Some(5));
    }

    #[test]
    fn receipts_survive_reopen() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("s.sqlite");
        drop({
            let store = store_with_sessions(&path);
            store
                .record_usage_receipt(&receipt("s-pi", "response:r1", NOON, 1))
                .unwrap();
            store
        });
        let reopened = SqliteStore::new(&path).unwrap();
        let summary = reopened.usage_window_summary(DAY_START, DAY_END).unwrap();
        assert_eq!(provider(&summary, "pi").reported.input_tokens, Some(10));
        assert_eq!(
            reopened
                .record_usage_receipt(&receipt("s-pi", "response:r1", NOON, 1))
                .unwrap(),
            ReceiptOutcome::Unchanged
        );
    }

    #[test]
    fn call_telemetry_reads_back_as_written_and_stays_unknown_when_absent() {
        let directory = tempfile::tempdir().unwrap();
        let store = store_with_sessions(&directory.path().join("s.sqlite"));
        let mut measured = receipt("s-claude", "result", NOON, 1);
        measured.api_calls = Some(2);
        measured.first_prompt_tokens = Some(1500);
        measured.peak_prompt_tokens = Some(1700);
        store.record_usage_receipt(&measured).unwrap();
        store
            .record_usage_receipt(&receipt("s-pi", "response:r1", NOON, 1))
            .unwrap();
        let receipts = store.usage_receipts_for_task("t1").unwrap();
        let claude = receipts
            .iter()
            .find(|r| r.session_id == "s-claude")
            .unwrap();
        assert_eq!(claude.api_calls, Some(2));
        assert_eq!(claude.first_prompt_tokens, Some(1500));
        assert_eq!(claude.peak_prompt_tokens, Some(1700));
        let pi = receipts.iter().find(|r| r.session_id == "s-pi").unwrap();
        assert_eq!(pi.api_calls, None);
        assert_eq!(pi.first_prompt_tokens, None);
        assert_eq!(pi.peak_prompt_tokens, None);
    }

    #[test]
    fn a_revised_call_count_replaces_the_stored_one() {
        let directory = tempfile::tempdir().unwrap();
        let store = store_with_sessions(&directory.path().join("s.sqlite"));
        let mut first = receipt("s-claude", "result", NOON, 100);
        first.api_calls = Some(2);
        store.record_usage_receipt(&first).unwrap();
        let mut revised = first.clone();
        revised.reported_at_ms = 200;
        revised.api_calls = Some(3);
        assert_eq!(
            store.record_usage_receipt(&revised).unwrap(),
            ReceiptOutcome::Replaced
        );
        let receipts = store.usage_receipts_for_task("t1").unwrap();
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0].api_calls, Some(3));
    }

    #[test]
    fn late_receipt_is_attributed_to_its_window_end_day() {
        let directory = tempfile::tempdir().unwrap();
        let store = store_with_sessions(&directory.path().join("s.sqlite"));
        let yesterday_end = DAY_START - 60_000;
        store
            .record_usage_receipt(&receipt(
                "s-pi",
                "response:late",
                yesterday_end,
                DAY_START + 1,
            ))
            .unwrap();
        let yesterday = store
            .usage_window_summary(DAY_START - 86_400_000, DAY_START)
            .unwrap();
        assert_eq!(provider(&yesterday, "pi").reported.input_tokens, Some(10));
        let today = store.usage_window_summary(DAY_START, DAY_END).unwrap();
        assert_eq!(provider(&today, "pi").reported.input_tokens, None);
        // The window is half-open: the boundary instant belongs to the later day.
        store
            .record_usage_receipt(&receipt("s-pi", "response:edge", DAY_START, DAY_START + 2))
            .unwrap();
        let today = store.usage_window_summary(DAY_START, DAY_END).unwrap();
        assert_eq!(provider(&today, "pi").reported.input_tokens, Some(10));
        let yesterday = store
            .usage_window_summary(DAY_START - 86_400_000, DAY_START)
            .unwrap();
        assert_eq!(provider(&yesterday, "pi").reported.input_tokens, Some(10));
    }

    #[test]
    fn reported_sessions_count_each_metric_from_provider_receipts_only() {
        let directory = tempfile::tempdir().unwrap();
        let store = store_with_sessions(&directory.path().join("s.sqlite"));
        let mut input_only = receipt("s-codex", "turn.completed:1", NOON, 1);
        input_only.output_tokens = None;
        store.record_usage_receipt(&input_only).unwrap();
        store
            .record_usage_receipt(&receipt("s-claude", "result", NOON, 1))
            .unwrap();
        let mut estimate = receipt("s-pi", "response:r1", NOON, 1);
        estimate.source = UsageSource::Estimated;
        store.record_usage_receipt(&estimate).unwrap();

        let summary = store.usage_window_summary(DAY_START, DAY_END).unwrap();
        let codex = provider(&summary, "codex");
        assert_eq!(codex.sessions_with_tokens, 1);
        assert_eq!(codex.reported_sessions.input_tokens, 1);
        assert_eq!(codex.reported_sessions.output_tokens, 0);
        assert_eq!(
            provider(&summary, "claude-code")
                .reported_sessions
                .output_tokens,
            1
        );
        let pi = provider(&summary, "pi");
        assert_eq!(pi.sessions_with_tokens, 1);
        assert_eq!(pi.reported_sessions, MetricSessions::default());
    }

    #[test]
    fn a_metric_counts_for_a_session_only_when_every_token_receipt_reports_it() {
        let directory = tempfile::tempdir().unwrap();
        let store = store_with_sessions(&directory.path().join("s.sqlite"));
        let mut codex_partial = receipt("s-codex", "turn.completed:2", NOON, 2);
        codex_partial.output_tokens = None;
        store
            .record_usage_receipt(&receipt("s-codex", "turn.completed:1", NOON, 1))
            .unwrap();
        store.record_usage_receipt(&codex_partial).unwrap();
        let mut claude_partial = receipt("s-claude", "result:1", NOON, 1);
        claude_partial.output_tokens = None;
        store.record_usage_receipt(&claude_partial).unwrap();
        store
            .record_usage_receipt(&receipt("s-claude", "result:2", NOON, 2))
            .unwrap();
        store
            .record_usage_receipt(&receipt("s-pi", "response:1", NOON, 1))
            .unwrap();
        store
            .record_usage_receipt(&receipt("s-pi", "response:2", NOON, 2))
            .unwrap();

        let summary = store.usage_window_summary(DAY_START, DAY_END).unwrap();
        // One receipt without output leaves the session unknown for output, in either order.
        for name in ["codex", "claude-code"] {
            let bucket = provider(&summary, name);
            assert_eq!(bucket.reported_sessions.input_tokens, 1, "{name}");
            assert_eq!(bucket.reported_sessions.output_tokens, 0, "{name}");
        }
        let codex = provider(&summary, "codex");
        assert_eq!(
            codex.reported.output_tokens,
            Some(5),
            "known counts still sum"
        );
        // Complete receipts still cover a session that has several of them.
        let pi = provider(&summary, "pi");
        assert_eq!(pi.reported_sessions.output_tokens, 1);
        assert_eq!(pi.reported.output_tokens, Some(10));
    }

    #[test]
    fn a_cost_only_receipt_leaves_every_metric_uncovered_for_its_session() {
        let directory = tempfile::tempdir().unwrap();
        let store = store_with_sessions(&directory.path().join("s.sqlite"));
        let mut complete = receipt("s-codex", "turn.completed:1", NOON, 1);
        complete.cache_read_tokens = Some(1);
        complete.cache_write_tokens = Some(1);
        store.record_usage_receipt(&complete).unwrap();
        let mut cost_only = receipt("s-codex", "cost:2", NOON, 2);
        cost_only.input_tokens = None;
        cost_only.cache_read_tokens = None;
        cost_only.cache_write_tokens = None;
        cost_only.output_tokens = None;
        cost_only.reasoning_tokens = None;
        cost_only.cost = Some((1_000, "USD".into()));
        store.record_usage_receipt(&cost_only).unwrap();

        let summary = store.usage_window_summary(DAY_START, DAY_END).unwrap();
        let codex = provider(&summary, "codex");
        assert_eq!(codex.sessions, 1);
        assert_eq!(codex.reported_sessions, MetricSessions::default());
        assert_eq!(codex.reported.input_tokens, Some(10));

        let mut only_complete = receipt("s-claude", "result", NOON, 1);
        only_complete.cache_read_tokens = Some(1);
        only_complete.cache_write_tokens = Some(1);
        store.record_usage_receipt(&only_complete).unwrap();
        let summary = store.usage_window_summary(DAY_START, DAY_END).unwrap();
        let claude = provider(&summary, "claude-code");
        assert_eq!(
            claude.reported_sessions,
            MetricSessions {
                input_tokens: 1,
                cache_read_tokens: 1,
                cache_write_tokens: 1,
                output_tokens: 1,
            }
        );
    }

    #[test]
    fn silent_providers_are_unknown_not_zero_and_sources_stay_apart() {
        let directory = tempfile::tempdir().unwrap();
        let store = store_with_sessions(&directory.path().join("s.sqlite"));
        let mut claude = receipt("s-claude", "result", NOON, 1);
        claude.cost = Some((8_638_800, "USD".into()));
        store.record_usage_receipt(&claude).unwrap();
        let mut estimate = receipt("s-claude", "result", NOON, 1);
        estimate.source = UsageSource::Estimated;
        estimate.input_tokens = Some(7);
        estimate.cost = Some((1, "EUR".into()));
        store.record_usage_receipt(&estimate).unwrap();
        store
            .record_usage_receipt(&receipt("s-codex", "turn.completed:1", NOON, 1))
            .unwrap();

        let summary = store.usage_window_summary(DAY_START, DAY_END).unwrap();
        let pi = provider(&summary, "pi");
        assert_eq!(
            (pi.sessions, pi.sessions_with_tokens, pi.sessions_with_cost),
            (1, 0, 0)
        );
        assert_eq!(pi.reported, UsageFigures::default());
        assert_eq!(pi.estimated, UsageFigures::default());

        let codex = provider(&summary, "codex");
        assert_eq!(codex.sessions_with_tokens, 1);
        assert_eq!(codex.sessions_with_cost, 0);
        assert!(
            codex.reported.costs.is_empty(),
            "no cost reported is not a zero cost"
        );

        let claude = provider(&summary, "claude-code");
        assert_eq!(claude.reported.input_tokens, Some(10));
        assert_eq!(claude.estimated.input_tokens, Some(7));
        assert_eq!(claude.reported.costs.get("USD"), Some(&8_638_800));
        assert_eq!(claude.estimated.costs.get("EUR"), Some(&1));
        assert_eq!(
            claude.estimated.costs.get("USD"),
            None,
            "currencies never merge"
        );

        assert_eq!(summary.totals.sessions, 3);
        assert_eq!(summary.totals.sessions_with_tokens, 2);
        assert_eq!(summary.totals.reported.input_tokens, Some(20));
    }

    /// A cost-less receipt with full token counts for `model`.
    fn priced(session: &str, key: &str, model: Option<&str>, tokens: [u64; 4]) -> UsageReceipt {
        let mut base = receipt(session, key, NOON, 1);
        base.input_tokens = Some(tokens[0]);
        base.cache_read_tokens = Some(tokens[1]);
        base.cache_write_tokens = Some(tokens[2]);
        base.output_tokens = Some(tokens[3]);
        base.model = model.map(str::to_owned);
        base
    }

    fn summary_of(
        receipts: &[UsageReceipt],
    ) -> (tempfile::TempDir, SqliteStore, UsageWindowSummary) {
        let directory = tempfile::tempdir().unwrap();
        let store = store_with_sessions(&directory.path().join("s.sqlite"));
        for receipt in receipts {
            store.record_usage_receipt(receipt).unwrap();
        }
        let summary = store.usage_window_summary(DAY_START, DAY_END).unwrap();
        (directory, store, summary)
    }

    #[test]
    fn each_model_is_estimated_from_its_own_price_and_kept_out_of_reported() {
        let (_dir, _store, summary) = summary_of(&[
            priced(
                "s-codex",
                "turn:1",
                Some("gpt-6-luna"),
                [1_000, 200, 0, 100],
            ),
            priced(
                "s-claude",
                "result",
                Some("claude-opus-5-5"),
                [2, 2_254, 1_360, 69],
            ),
        ]);
        let codex = provider(&summary, "codex");
        assert_eq!(codex.estimated.costs.get("USD"), Some(&152_000));
        assert_eq!(codex.sessions_with_estimated_cost, 1);
        assert_eq!(codex.sessions_needing_estimate, 1);
        assert_eq!(codex.sessions_with_known_cost, 1);
        assert_eq!(codex.sessions_with_cost, 0);
        assert!(codex.reported.costs.is_empty(), "never stored as reported");
        assert_eq!(codex.estimated.input_tokens, None, "tokens are not doubled");
        let claude = provider(&summary, "claude-code");
        assert_eq!(claude.estimated.costs.get("USD"), Some(&8_638_800));
        assert_eq!(summary.totals.estimated.costs.get("USD"), Some(&8_790_800));
        assert_eq!(summary.totals.sessions_with_estimated_cost, 2);
    }

    #[test]
    fn an_unknown_or_missing_model_is_unknown_not_zero() {
        let (_dir, _store, summary) = summary_of(&[
            priced(
                "s-codex",
                "turn:1",
                Some("gpt-9-future"),
                [1_000, 0, 0, 100],
            ),
            priced("s-claude", "result", None, [1_000, 0, 0, 100]),
        ]);
        for name in ["codex", "claude-code"] {
            let bucket = provider(&summary, name);
            assert!(bucket.estimated.costs.is_empty(), "{name}");
            assert_eq!(bucket.sessions_with_estimated_cost, 0, "{name}");
            assert_eq!(bucket.sessions_needing_estimate, 1, "{name}");
            assert_eq!(bucket.sessions_with_known_cost, 0, "{name}");
        }
    }

    #[test]
    fn a_missing_token_count_leaves_the_estimate_unknown() {
        let mut no_output = priced("s-codex", "turn:1", Some("gpt-6-luna"), [1_000, 0, 0, 100]);
        no_output.output_tokens = None;
        let mut no_cache = priced(
            "s-claude",
            "result",
            Some("claude-opus-5-5"),
            [10, 0, 0, 10],
        );
        no_cache.cache_read_tokens = None;
        let (_dir, _store, summary) = summary_of(&[no_output, no_cache]);
        assert!(summary.totals.estimated.costs.is_empty());
        assert_eq!(summary.totals.sessions_needing_estimate, 2);
        assert_eq!(summary.totals.sessions_with_estimated_cost, 0);
    }

    #[test]
    fn a_session_is_estimated_whole_or_not_at_all() {
        let (_dir, _store, summary) = summary_of(&[
            priced(
                "s-codex",
                "turn:1",
                Some("gpt-6-luna"),
                [1_000, 200, 0, 100],
            ),
            priced("s-codex", "turn:2", None, [1_000, 200, 0, 100]),
        ]);
        let codex = provider(&summary, "codex");
        assert!(codex.estimated.costs.is_empty(), "no partial sum");
        assert_eq!(codex.sessions_needing_estimate, 1);
        assert_eq!(codex.sessions_with_estimated_cost, 0);
    }

    #[test]
    fn reported_and_estimated_mix_without_double_counting_or_overwriting() {
        let mut reported = priced(
            "s-claude",
            "result",
            Some("claude-opus-5-5"),
            [2, 2_254, 1_360, 69],
        );
        reported.cost = Some((9_000_000, "USD".into()));
        let (_dir, _store, summary) = summary_of(&[
            reported,
            priced(
                "s-codex",
                "turn:1",
                Some("gpt-6-luna"),
                [1_000, 200, 0, 100],
            ),
            priced("s-pi", "response:r1", Some("gpt-9-future"), [1, 1, 0, 1]),
        ]);
        let claude = provider(&summary, "claude-code");
        assert_eq!(claude.reported.costs.get("USD"), Some(&9_000_000));
        assert!(
            claude.estimated.costs.is_empty(),
            "reported is not re-estimated"
        );
        assert_eq!(claude.sessions_needing_estimate, 0);
        assert_eq!(claude.sessions_with_known_cost, 1);
        assert_eq!(summary.totals.reported.costs.get("USD"), Some(&9_000_000));
        assert_eq!(summary.totals.estimated.costs.get("USD"), Some(&152_000));
        assert_eq!(summary.totals.sessions, 3);
        assert_eq!(summary.totals.sessions_with_cost, 1);
        assert_eq!(summary.totals.sessions_with_estimated_cost, 1);
        assert_eq!(summary.totals.sessions_with_known_cost, 2);
        assert_eq!(summary.totals.sessions_needing_estimate, 2);
    }

    #[test]
    fn a_stored_estimate_suppresses_the_native_one() {
        let mut stored = priced("s-codex", "turn:1", Some("gpt-6-luna"), [1, 1, 0, 1]);
        stored.source = UsageSource::Estimated;
        stored.cost = Some((5, "USD".into()));
        let (_dir, _store, summary) = summary_of(&[
            stored,
            priced(
                "s-codex",
                "turn:2",
                Some("gpt-6-luna"),
                [1_000, 200, 0, 100],
            ),
        ]);
        let codex = provider(&summary, "codex");
        assert_eq!(codex.estimated.costs.get("USD"), Some(&5));
        assert_eq!(codex.sessions_with_estimated_cost, 1);
    }

    #[test]
    fn summarising_does_not_rewrite_stored_receipts() {
        let directory = tempfile::tempdir().unwrap();
        let store = store_with_sessions(&directory.path().join("s.sqlite"));
        let original = priced(
            "s-codex",
            "turn:1",
            Some("gpt-6-luna"),
            [1_000, 200, 0, 100],
        );
        store.record_usage_receipt(&original).unwrap();
        store.usage_window_summary(DAY_START, DAY_END).unwrap();
        let rows = store
            .call(|pool| async move {
                Ok(
                    sqlx::query("SELECT source, cost_nanos, currency, model FROM usage_receipts")
                        .fetch_all(&pool)
                        .await?
                        .into_iter()
                        .map(|row| {
                            (
                                row.get::<String, _>("source"),
                                row.get::<Option<i64>, _>("cost_nanos"),
                                row.get::<Option<String>, _>("currency"),
                                row.get::<Option<String>, _>("model"),
                            )
                        })
                        .collect::<Vec<_>>(),
                )
            })
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].1, None);
        assert_eq!(rows[0].2, None);
        assert_eq!(rows[0].3.as_deref(), Some("gpt-6-luna"));
        assert_ne!(rows[0].0, "estimated");
    }

    #[test]
    fn a_null_field_inside_a_receipt_stays_unknown_not_zero() {
        let directory = tempfile::tempdir().unwrap();
        let store = store_with_sessions(&directory.path().join("s.sqlite"));
        // Cost-only receipt, like a Claude result that reported no tokens.
        let mut cost_only = receipt("s-claude", "result", NOON, 1);
        cost_only.input_tokens = None;
        cost_only.output_tokens = None;
        cost_only.cost = Some((5, "USD".into()));
        store.record_usage_receipt(&cost_only).unwrap();
        // Tokens without a cache figure.
        store
            .record_usage_receipt(&receipt("s-codex", "turn.completed:1", NOON, 1))
            .unwrap();

        let summary = store.usage_window_summary(DAY_START, DAY_END).unwrap();
        let claude = provider(&summary, "claude-code");
        assert_eq!(claude.reported.input_tokens, None);
        assert_eq!(claude.reported.output_tokens, None);
        assert_eq!(
            (
                claude.sessions,
                claude.sessions_with_tokens,
                claude.sessions_with_cost
            ),
            (1, 0, 1),
            "a cost-only receipt covers the session for cost, not tokens"
        );
        let codex = provider(&summary, "codex");
        assert_eq!(codex.reported.input_tokens, Some(10));
        assert_eq!(codex.reported.cache_read_tokens, None);
        assert_eq!(codex.reported.cache_write_tokens, None);
        assert_eq!(codex.reported.reasoning_tokens, None);
        assert_eq!(summary.totals.reported.cache_read_tokens, None);
        assert_eq!(summary.totals.reported.input_tokens, Some(10));
    }

    #[test]
    fn session_coverage_follows_start_time_and_receipts() {
        let directory = tempfile::tempdir().unwrap();
        let store = store_with_sessions(&directory.path().join("s.sqlite"));
        let set_start = |session: &'static str, at: &'static str| {
            store
                .call(move |pool| async move {
                    sqlx::query("UPDATE durable_events SET created_at = ? WHERE kind = 'session.created' AND session_id = ?")
                        .bind(at)
                        .bind(session)
                        .execute(&pool)
                        .await?;
                    Ok(())
                })
                .unwrap();
        };
        // DAY_START is 2026-01-02 00:00:00 UTC; DAY_END is the next midnight.
        set_start("s-codex", "2026-01-02 00:00:00");
        set_start("s-claude", "2026-01-03 00:00:00");
        set_start("s-pi", "2026-01-01 23:59:59");
        let summary = store.usage_window_summary(DAY_START, DAY_END).unwrap();
        let sessions = |name: &str| {
            summary
                .providers
                .iter()
                .find(|entry| entry.provider == name)
                .map(|entry| entry.bucket.sessions)
        };
        assert_eq!(sessions("codex"), Some(1), "start is inclusive");
        assert_eq!(sessions("claude-code"), None, "end is exclusive");
        assert_eq!(sessions("pi"), None, "before the window");

        // A receipt in the window covers a session that started elsewhere.
        store
            .record_usage_receipt(&receipt("s-pi", "m", NOON, 1))
            .unwrap();
        let summary = store.usage_window_summary(DAY_START, DAY_END).unwrap();
        let pi = provider(&summary, "pi");
        assert_eq!((pi.sessions, pi.sessions_with_tokens), (1, 1));
    }

    #[test]
    fn chat_turn_receipts_count_under_their_runtime_and_survive_a_history_clear() {
        let directory = tempfile::tempdir().unwrap();
        let store = store_with_sessions(&directory.path().join("s.sqlite"));
        let target = crate::ConversationTarget::Global;
        store
            .begin_conversation_turn_as(
                &target,
                "turn-1",
                "hi",
                "claude-code",
                "1",
                crate::TurnTrigger::User,
                Vec::new(),
            )
            .unwrap();
        let chat = |turn: &str, at: u64| crate::ConversationUsageReceipt {
            conversation_id: "conversation:global".into(),
            turn_id: turn.into(),
            trigger: crate::TurnTrigger::User,
            receipt_key: "result".into(),
            reported_at_ms: at,
            input_tokens: Some(3),
            cache_read_tokens: None,
            cache_write_tokens: None,
            output_tokens: Some(4),
            reasoning_tokens: None,
            cost: Some((20, "USD".into())),
            model: None,
        };
        store
            .record_conversation_usage(&chat("turn-1", NOON))
            .unwrap();
        store
            .record_conversation_usage(&chat("no-turn", NOON))
            .unwrap();
        store
            .record_conversation_usage(&chat("tomorrow", DAY_END))
            .unwrap();
        let mut task = receipt("s-claude", "result", NOON, 1);
        task.cost = Some((100, "USD".into()));
        store.record_usage_receipt(&task).unwrap();
        store
            .finish_conversation_turn("turn-1", &crate::TurnOutcome::Completed)
            .unwrap();
        assert!(store.clear_conversation_history(&target).unwrap().cleared);

        let summary = store.usage_window_summary(DAY_START, DAY_END).unwrap();
        let claude = provider(&summary, "claude-code");
        assert_eq!((claude.sessions, claude.sessions_with_cost), (2, 2));
        assert_eq!(claude.reported.costs.get("USD"), Some(&120));
        assert_eq!(claude.reported.input_tokens, Some(13));
        assert_eq!(
            provider(&summary, "unknown").reported.costs.get("USD"),
            Some(&20),
            "a receipt with no turn to name its provider is still counted"
        );
        assert_eq!(summary.totals.reported.costs.get("USD"), Some(&140));
    }

    #[test]
    fn costs_are_summed_per_provider_and_in_the_grand_total() {
        let directory = tempfile::tempdir().unwrap();
        let store = store_with_sessions(&directory.path().join("s.sqlite"));
        for (session, key, nanos) in [
            ("s-claude", "result", 100),
            ("s-claude", "result-2", 250),
            ("s-codex", "cost", 7),
        ] {
            let mut priced = receipt(session, key, NOON, 1);
            priced.cost = Some((nanos, "USD".into()));
            store.record_usage_receipt(&priced).unwrap();
        }
        let summary = store.usage_window_summary(DAY_START, DAY_END).unwrap();
        assert_eq!(
            provider(&summary, "claude-code").reported.costs.get("USD"),
            Some(&350)
        );
        assert_eq!(
            provider(&summary, "codex").reported.costs.get("USD"),
            Some(&7)
        );
        assert_eq!(summary.totals.reported.costs.get("USD"), Some(&357));
        assert_eq!(summary.totals.sessions_with_cost, 2);
    }

    #[test]
    fn token_sums_saturate_instead_of_wrapping() {
        let directory = tempfile::tempdir().unwrap();
        let store = store_with_sessions(&directory.path().join("s.sqlite"));
        for key in ["a", "b", "c"] {
            let mut huge = receipt("s-codex", key, NOON, 1);
            huge.input_tokens = Some(i64::MAX as u64);
            store.record_usage_receipt(&huge).unwrap();
        }
        let summary = store.usage_window_summary(DAY_START, DAY_END).unwrap();
        assert_eq!(
            provider(&summary, "codex").reported.input_tokens,
            Some(u64::MAX)
        );
    }

    #[test]
    fn model_text_is_truncated_on_a_character_boundary() {
        let directory = tempfile::tempdir().unwrap();
        let store = store_with_sessions(&directory.path().join("s.sqlite"));
        let stored = |key: &'static str| {
            store
                .call(move |pool| async move {
                    Ok(sqlx::query_scalar::<_, Option<String>>(
                        "SELECT model FROM usage_receipts WHERE receipt_key = ?",
                    )
                    .bind(key)
                    .fetch_one(&pool)
                    .await?)
                })
                .unwrap()
        };
        let mut long = receipt("s-claude", "long", NOON, 1);
        long.model = Some("m".repeat(MAX_MODEL_BYTES + 500));
        store.record_usage_receipt(&long).unwrap();
        assert_eq!(stored("long"), Some("m".repeat(MAX_MODEL_BYTES)));

        // A 3-byte character straddling the limit is dropped whole.
        let mut wide = receipt("s-claude", "wide", NOON, 1);
        wide.model = Some(format!("{}{}", "m".repeat(MAX_MODEL_BYTES - 1), "€€"));
        store.record_usage_receipt(&wide).unwrap();
        assert_eq!(stored("wide"), Some("m".repeat(MAX_MODEL_BYTES - 1)));

        let mut exact = receipt("s-claude", "exact", NOON, 1);
        exact.model = Some("m".repeat(MAX_MODEL_BYTES));
        store.record_usage_receipt(&exact).unwrap();
        assert_eq!(stored("exact"), Some("m".repeat(MAX_MODEL_BYTES)));
        store
            .record_usage_receipt(&receipt("s-claude", "none", NOON, 1))
            .unwrap();
        assert_eq!(stored("none"), None);
    }

    #[test]
    fn an_empty_window_has_no_providers() {
        let directory = tempfile::tempdir().unwrap();
        let store = store_with_sessions(&directory.path().join("s.sqlite"));
        let summary = store
            .usage_window_summary(DAY_END, DAY_END + 86_400_000)
            .unwrap();
        assert_eq!(summary, UsageWindowSummary::default());
        assert!(store.usage_window_summary(DAY_END, DAY_END).is_err());
    }

    #[test]
    fn invalid_receipts_and_unknown_sessions_are_rejected() {
        let directory = tempfile::tempdir().unwrap();
        let store = store_with_sessions(&directory.path().join("s.sqlite"));
        let mut ghost = receipt("ghost", "k", NOON, 1);
        assert!(matches!(
            store.record_usage_receipt(&ghost),
            Err(StoreError::NoSession { .. })
        ));
        ghost.session_id = "s-pi".into();
        ghost.receipt_key = String::new();
        assert!(store.record_usage_receipt(&ghost).is_err());
        ghost.receipt_key = "k".repeat(129);
        assert!(store.record_usage_receipt(&ghost).is_err());
        ghost.receipt_key = "k".into();
        ghost.window_start_ms = ghost.window_end_ms + 1;
        assert!(store.record_usage_receipt(&ghost).is_err());
        ghost.window_start_ms = 0;
        ghost.input_tokens = Some(u64::MAX);
        assert!(store.record_usage_receipt(&ghost).is_err());
        ghost.input_tokens = None;
        ghost.cost = Some((1, "U".into()));
        assert!(store.record_usage_receipt(&ghost).is_err());
    }

    #[test]
    fn migration_applies_to_an_existing_data_directory_without_losing_data() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("s.sqlite");
        drop(store_with_sessions(&path));
        // Rewind to the pre-0020 schema, as an upgraded data directory would be.
        let rewound = SqliteStore::new(&path).unwrap();
        rewound
            .call(|pool| async move {
                sqlx::query("DROP TABLE usage_receipts")
                    .execute(&pool)
                    .await?;
                sqlx::query("DELETE FROM _sqlx_migrations WHERE version IN (20, 125)")
                    .execute(&pool)
                    .await?;
                Ok(())
            })
            .unwrap();
        drop(rewound);

        let upgraded = SqliteStore::new(&path).unwrap();
        assert_eq!(upgraded.get("t1").unwrap().contract.id, "t1");
        assert_eq!(upgraded.get("t1").unwrap().sessions.len(), 3);
        let summary = upgraded.usage_window_summary(DAY_START, DAY_END).unwrap();
        assert_eq!(summary.totals.sessions, 3);
        assert_eq!(summary.totals.sessions_with_tokens, 0);
        upgraded
            .record_usage_receipt(&receipt("s-pi", "response:r1", NOON, 1))
            .unwrap();
        let versions = upgraded
            .call(|pool| async move {
                Ok(sqlx::query_scalar::<_, i64>(
                    "SELECT version FROM _sqlx_migrations WHERE success = 1 ORDER BY version",
                )
                .fetch_all(&pool)
                .await?)
            })
            .unwrap();
        assert!(versions.contains(&20));
    }
}
