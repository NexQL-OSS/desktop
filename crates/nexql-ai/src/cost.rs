use crate::provider::AiProviderKind;

/// Rough ~4-chars-per-token estimator used before sending outbound payloads.
pub fn estimate_tokens(text: &str) -> usize {
    let chars = text.chars().count();
    chars.div_ceil(4)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetStatus {
    Ok,
    Warning80Pct,
    Exceeded,
}

/// Per-session / monthly USD budget tracker with 80% soft warning and hard cap.
#[derive(Debug, Clone)]
pub struct BudgetTracker {
    pub monthly_limit_usd: f64,
    pub spent_usd: f64,
}

impl BudgetTracker {
    pub fn new(monthly_limit_usd: f64) -> Self {
        Self {
            monthly_limit_usd: monthly_limit_usd.max(0.0),
            spent_usd: 0.0,
        }
    }

    pub fn status(&self) -> BudgetStatus {
        if self.monthly_limit_usd <= 0.0 {
            return BudgetStatus::Ok;
        }
        let ratio = self.spent_usd / self.monthly_limit_usd;
        if ratio >= 1.0 {
            BudgetStatus::Exceeded
        } else if ratio >= 0.8 {
            BudgetStatus::Warning80Pct
        } else {
            BudgetStatus::Ok
        }
    }

    pub fn record_usage(
        &mut self,
        input_tokens: usize,
        output_tokens: usize,
        provider: AiProviderKind,
    ) -> f64 {
        let (in_per_m, out_per_m) = match provider {
            AiProviderKind::Offline | AiProviderKind::LocalOllama | AiProviderKind::LmStudio => {
                (0.0, 0.0)
            }
            AiProviderKind::OpenAi => (2.50, 10.00),
            AiProviderKind::Anthropic => (3.00, 15.00),
            AiProviderKind::Gemini => (1.25, 5.00),
            AiProviderKind::OpenRouter | AiProviderKind::Custom => (2.50, 10.00),
            AiProviderKind::DeepSeek => (0.30, 1.20),
            AiProviderKind::Moonshot => (0.60, 2.50),
            AiProviderKind::Mistral => (2.00, 6.00),
            // Billed by the CLI's own plan, not by this app.
            _ => (0.0, 0.0),
        };
        let cost = (input_tokens as f64 / 1_000_000.0) * in_per_m
            + (output_tokens as f64 / 1_000_000.0) * out_per_m;
        self.spent_usd += cost;
        cost
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_tracker_triggers_80_pct_warning_and_exceeded() {
        let mut tracker = BudgetTracker::new(0.015);
        assert_eq!(tracker.status(), BudgetStatus::Ok);
        // 1M output @ $15/M scaled down: 850 tokens output at Anthropic = $0.01275 (> 80% of 0.015)
        tracker.record_usage(0, 850, AiProviderKind::Anthropic);
        assert_eq!(tracker.status(), BudgetStatus::Warning80Pct);
        tracker.record_usage(0, 500, AiProviderKind::Anthropic);
        assert_eq!(tracker.status(), BudgetStatus::Exceeded);
    }

    #[test]
    fn local_providers_incur_zero_cost() {
        let mut tracker = BudgetTracker::new(1.0);
        let cost = tracker.record_usage(50_000, 50_000, AiProviderKind::LocalOllama);
        assert_eq!(cost, 0.0);
        assert_eq!(tracker.status(), BudgetStatus::Ok);
    }
}
