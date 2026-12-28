//! Public API price ratios for weighting token use into cost units (U9).
//!
//! Sources (checked 2026-12-28), USD per 1 million tokens:
//!
//! - Claude (`https://claude.com/pricing`, `https://www.anthropic.com/pricing`):
//!   - Fable 5.2: input $8.00, cached $0.20, 5m write $10.00 (1.25x), 1h write $16.00 (2x), output $40.00
//!   - Opus 5.5 / 5.6 (regular top model): input $4.00, cached $0.20, 5m write $5.00, 1h write $8.00, output $20.00
//!   - Sonnet 5.5 / 5.6: input $2.00, cached $0.10, 5m write $2.50, 1h write $4.00, output $10.00
//!   - Haiku 5.5 (<=100K base tier; >100K tier is 5x, not tracked per request here):
//!     input $0.10, cached $0.01, 5m write $0.125, 1h write $0.20, output $0.50
//!
//! - OpenAI (`https://openai.com/api/pricing/`):
//!   - Standard speed (<=272K short-context tier; >272K is 2x input / 1.5x output, not tracked per request here):
//!     - GPT-6.3 / 6.2 Astra: input $8.00, cached $0.40, output $40.00
//!     - GPT-6.2 / 6.1 Sol (regular top model): input $2.00, cached $0.10, output $10.00
//!     - GPT-6.1 Terra: input $1.00, cached $0.05, output $5.00
//!     - GPT-6 Luna: input $0.10, cached $0.01, output $0.50
//!   - Fast speed (`-fast` suffix): 2x standard across input, cached input and output.
//!   - OpenAI does not price cache writes separately; if reported, they are weighted at the input rate.
//!   - Models not listed on the price page (e.g. `gpt-6.1-sol-daybreak`) are not given invented rates and fall back
//!     to the regular top model (Sol) while being named in `unknownModels`.
//!
//! - Gemini (`https://ai.google.dev/gemini-api/docs/pricing`):
//!   - Gemini 4 Carbon (regular top model; Gemini 4 Argon routes to Carbon at Carbon pricing):
//!     input $4.00, cached $2.00, output $20.00
//!   - Gemini 4 Neon: input $3.00, cached $1.50, output $15.00
//!   - Gemini 4 Hydrogen: input $1.50, cached $0.75, output $7.50
//!   - Effort suffixes (`-low`, `-medium`, `-high`, `-xhigh`, `-max`) are stripped for lookup only; the model name is
//!     kept as written. Models not listed on the price page (e.g. `gemini-pro-orchestrator-*`) fall back to Carbon and
//!     are named in `unknownModels`.

/// Per-million-token USD rates used as relative cost weights within a provider.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModelRates {
    pub input: f64,
    pub cached: f64,
    pub write_5m: f64,
    pub write_1h: f64,
    pub output: f64,
}

impl ModelRates {
    const fn claude(input: f64, cached: f64, output: f64) -> Self {
        Self {
            input,
            cached,
            write_5m: input * 1.25,
            write_1h: input * 2.0,
            output,
        }
    }

    const fn plain(input: f64, cached: f64, output: f64) -> Self {
        Self {
            input,
            cached,
            write_5m: input,
            write_1h: input,
            output,
        }
    }

    const fn doubled(self) -> Self {
        Self {
            input: self.input * 2.0,
            cached: self.cached * 2.0,
            write_5m: self.write_5m * 2.0,
            write_1h: self.write_1h * 2.0,
            output: self.output * 2.0,
        }
    }
}

const CLAUDE_FABLE: ModelRates = ModelRates::claude(8.0, 0.20, 40.0);
const CLAUDE_OPUS: ModelRates = ModelRates::claude(4.0, 0.20, 20.0);
const CLAUDE_SONNET: ModelRates = ModelRates::claude(2.0, 0.10, 10.0);
const CLAUDE_HAIKU: ModelRates = ModelRates::claude(0.10, 0.01, 0.50);

const OPENAI_ASTRA: ModelRates = ModelRates::plain(8.0, 0.40, 40.0);
const OPENAI_SOL: ModelRates = ModelRates::plain(2.0, 0.10, 10.0);
const OPENAI_TERRA: ModelRates = ModelRates::plain(1.0, 0.05, 5.0);
const OPENAI_LUNA: ModelRates = ModelRates::plain(0.10, 0.01, 0.50);

const GEMINI_CARBON: ModelRates = ModelRates::plain(4.0, 2.0, 20.0);
const GEMINI_NEON: ModelRates = ModelRates::plain(3.0, 1.5, 15.0);
const GEMINI_HYDROGEN: ModelRates = ModelRates::plain(1.5, 0.75, 7.5);

/// Infers the provider (`openai`, `claude` or `gemini`) from a model identifier.
pub fn provider_for_model(model: &str) -> Option<&'static str> {
    let lower = model.to_ascii_lowercase();
    if lower.starts_with("claude-") || matches!(lower.as_str(), "opus" | "sonnet" | "haiku" | "fable") {
        Some("claude")
    } else if lower.starts_with("gpt-")
        || lower.starts_with("o1")
        || lower.starts_with("o3")
        || lower.starts_with("o4")
        || lower.starts_with("codex")
    {
        Some("openai")
    } else if lower.starts_with("gemini-") {
        Some("gemini")
    } else {
        None
    }
}

/// Normalizes provider names from threads.json or homes (`chatgpt` -> `openai`, `anthropic` -> `claude`, etc.).
pub fn normalize_provider(name: &str) -> &'static str {
    match name.to_ascii_lowercase().as_str() {
        "openai" | "chatgpt" | "codex" => "openai",
        "gemini" | "antigravity" | "google" => "gemini",
        _ => "claude",
    }
}

/// Strips `[1m]` context tags and trailing effort suffixes when matching a model against the price table.
fn strip_gemini_effort(name: &str) -> &str {
    for suffix in ["-xhigh", "-high", "-medium", "-low", "-max"] {
        if let Some(base) = name.strip_suffix(suffix) {
            return base;
        }
    }
    name
}

fn strip_context_tag(name: &str) -> &str {
    name.split('[').next().unwrap_or(name)
}

/// Looks up the price rates for `(provider, model)`.
/// Returns `(rates, true)` when listed in the price table, or `(regular_top_model_rates, false)` when unknown (U9).
pub fn rates_for(provider: &str, model: &str) -> (ModelRates, bool) {
    let lower = strip_context_tag(&model.to_ascii_lowercase()).to_owned();
    match provider {
        "claude" => {
            if lower.starts_with("claude-fable") || lower == "fable" {
                (CLAUDE_FABLE, true)
            } else if lower.starts_with("claude-opus") || lower == "opus" {
                (CLAUDE_OPUS, true)
            } else if lower.starts_with("claude-sonnet") || lower == "sonnet" {
                (CLAUDE_SONNET, true)
            } else if lower.starts_with("claude-haiku") || lower == "haiku" {
                (CLAUDE_HAIKU, true)
            } else {
                (CLAUDE_OPUS, false)
            }
        }
        "openai" => {
            let (base, fast) = match lower.strip_suffix("-fast") {
                Some(b) => (b, true),
                None => (lower.as_str(), false),
            };
            let known = match base {
                "gpt-6.3-astra" | "gpt-6.2-astra" | "gpt-6-astra" => Some(OPENAI_ASTRA),
                "gpt-6.2-sol" | "gpt-6.1-sol" | "gpt-6-sol" => Some(OPENAI_SOL),
                "gpt-6.1-terra" | "gpt-6-terra" => Some(OPENAI_TERRA),
                "gpt-6-luna" | "gpt-6.1-luna" => Some(OPENAI_LUNA),
                _ => None,
            };
            match known {
                Some(rates) => (if fast { rates.doubled() } else { rates }, true),
                None => (OPENAI_SOL, false),
            }
        }
        "gemini" => {
            let base = strip_gemini_effort(&lower);
            match base {
                "gemini-4-carbon" | "gemini-4-argon" => (GEMINI_CARBON, true),
                "gemini-4-neon" => (GEMINI_NEON, true),
                "gemini-4-hydrogen" => (GEMINI_HYDROGEN, true),
                _ => (GEMINI_CARBON, false),
            }
        }
        _ => (CLAUDE_OPUS, false),
    }
}

/// Weighted cost in USD (cost units) for a token bucket.
pub fn cost_units(rates: &ModelRates, input: u64, cached: u64, write_5m: u64, write_1h: u64, output: u64) -> f64 {
    (input as f64 * rates.input
        + cached as f64 * rates.cached
        + write_5m as f64 * rates.write_5m
        + write_1h as f64 * rates.write_1h
        + output as f64 * rates.output)
        / 1_000_000.0
}
