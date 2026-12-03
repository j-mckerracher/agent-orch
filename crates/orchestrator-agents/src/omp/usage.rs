//! OMP usage parsing for per-turn `message_end` and cumulative `get_session_stats`.

use serde_json::{Map, Value};

use crate::usage::{ReportedCost, UsageReport};

fn count(object: &Map<String, Value>, key: &str) -> Option<u64> {
    object.get(key).and_then(Value::as_u64)
}

fn nonempty_string(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn qualified_model(provider: Option<&Value>, model: Option<&Value>) -> Option<String> {
    let model = nonempty_string(model)?;
    if model.contains('/') {
        return Some(model);
    }
    match nonempty_string(provider) {
        Some(provider) => Some(format!("{provider}/{model}")),
        None => Some(model),
    }
}

/// Parse an OMP `message_end` assistant record into a [`UsageReport`].
/// Preserves `provider/model` when the message carries both `provider` and `model`.
pub fn omp_message_end_usage(record: &Map<String, Value>) -> Option<UsageReport> {
    let message = record.get("message")?.as_object()?;
    if message.get("role")?.as_str()? != "assistant" {
        return None;
    }
    let usage = message.get("usage")?.as_object()?;
    let all_zero = ["input", "output", "cacheRead", "cacheWrite", "reasoning"]
        .iter()
        .all(|key| count(usage, key).unwrap_or(0) == 0);
    if all_zero {
        return None;
    }
    let timestamp = message.get("timestamp").and_then(Value::as_u64);
    let receipt_key = match nonempty_string(message.get("responseId")) {
        Some(id) => format!("omp:response:{id}"),
        None => format!("omp:message:{}", timestamp?),
    };
    let cost = usage
        .get("cost")
        .and_then(|c| {
            c.as_f64()
                .or_else(|| c.get("total").and_then(Value::as_f64))
        })
        .and_then(ReportedCost::from_usd);

    let report = UsageReport {
        receipt_key,
        model: qualified_model(message.get("provider"), message.get("model")),
        input_tokens: count(usage, "input"),
        cache_read_tokens: count(usage, "cacheRead"),
        cache_write_tokens: count(usage, "cacheWrite"),
        output_tokens: count(usage, "output"),
        reasoning_tokens: count(usage, "reasoning"),
        cost,
        occurred_at_ms: timestamp,
        api_calls: None,
        first_prompt_tokens: None,
        peak_prompt_tokens: None,
    };
    if report.input_tokens.is_some()
        || report.cache_read_tokens.is_some()
        || report.cache_write_tokens.is_some()
        || report.output_tokens.is_some()
        || report.cost.is_some()
    {
        Some(report)
    } else {
        None
    }
}

/// Parse OMP `get_session_stats` `.data` payload into a cumulative [`UsageReport`].
pub fn omp_session_stats_usage(
    data: &Value,
    session_id: &str,
    model: Option<&str>,
) -> Option<UsageReport> {
    let object = data.as_object()?;
    let tokens = object.get("tokens").and_then(Value::as_object)?;
    let input = count(tokens, "input");
    let output = count(tokens, "output");
    let reasoning = count(tokens, "reasoning");
    let cache_read = count(tokens, "cacheRead");
    let cache_write = count(tokens, "cacheWrite");
    let cost = object
        .get("cost")
        .and_then(|c| {
            c.as_f64()
                .or_else(|| c.get("total").and_then(Value::as_f64))
        })
        .and_then(ReportedCost::from_usd);
    let all_zero = [input, output, cache_read, cache_write]
        .iter()
        .all(|v| v.unwrap_or(0) == 0);
    if all_zero && cost.is_none() {
        return None;
    }
    Some(UsageReport {
        receipt_key: format!("omp:session:{session_id}"),
        model: model.map(str::to_owned),
        input_tokens: input,
        cache_read_tokens: cache_read,
        cache_write_tokens: cache_write,
        output_tokens: output,
        reasoning_tokens: reasoning,
        cost,
        occurred_at_ms: None,
        api_calls: None,
        first_prompt_tokens: None,
        peak_prompt_tokens: None,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn parses_message_end_with_provider_model_and_cost() {
        let record = json!({
            "type": "message_end",
            "message": {
                "role": "assistant",
                "provider": "anthropic",
                "model": "claude-sonnet-4-5",
                "responseId": "resp_1",
                "timestamp": 1732900000000u64,
                "usage": {
                    "input": 1200,
                    "output": 340,
                    "reasoning": 50,
                    "cacheRead": 400,
                    "cacheWrite": 100,
                    "cost": { "total": 0.0125 }
                }
            }
        });
        let report = omp_message_end_usage(record.as_object().unwrap()).expect("usage");
        assert_eq!(report.receipt_key, "omp:response:resp_1");
        assert_eq!(report.model.as_deref(), Some("anthropic/claude-sonnet-4-5"));
        assert_eq!(report.input_tokens, Some(1200));
        assert_eq!(report.output_tokens, Some(340));
        assert_eq!(report.reasoning_tokens, Some(50));
        assert_eq!(report.cache_read_tokens, Some(400));
        assert_eq!(report.cache_write_tokens, Some(100));
        assert_eq!(report.cost.as_ref().map(|c| c.nanos), Some(12_500_000));
    }

    #[test]
    fn parses_session_stats_totals() {
        let data = json!({
            "tokens": {
                "input": 5000,
                "output": 900,
                "reasoning": 120,
                "cacheRead": 2000,
                "cacheWrite": 300
            },
            "cost": 0.045
        });
        let report = omp_session_stats_usage(
            &data,
            "01950000-0000-7000-8000-000000000001",
            Some("openai-codex/gpt-5"),
        )
        .expect("stats");
        assert_eq!(
            report.receipt_key,
            "omp:session:01950000-0000-7000-8000-000000000001"
        );
        assert_eq!(report.model.as_deref(), Some("openai-codex/gpt-5"));
        assert_eq!(report.input_tokens, Some(5000));
        assert_eq!(report.cost.as_ref().map(|c| c.nanos), Some(45_000_000));
    }
}
