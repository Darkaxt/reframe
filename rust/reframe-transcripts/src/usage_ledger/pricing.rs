//! Public API price ratios for weighting token use into cost units (U9).
//!
//! Sources (checked 2026-12-28), USD per 1 million tokens:
//!
//! - Claude (`https://platform.claude.com/docs/en/about-claude/pricing`):
//!   - 5m cache write = 1.25x input; 1h cache write = 2x input.
//!   - Fable 5.2: 8.00 / 0.20 / 40.00; Fable 5.1: 10.00 / 0.25 / 50.00; Fable 5: 10.00 / 1.00 / 50.00
//!   - Opus 5.5, 5.6 (regular top fallback): 4.00 / 0.20 / 20.00
//!   - Opus 5, 4.5 to 4.8: 5.00 / 0.50 / 25.00
//!   - Sonnet 5.5, 5.6: 2.00 / 0.10 / 10.00; Sonnet 5: 2.00 / 0.20 / 10.00; Sonnet 4.6: 3.00 / 0.30 / 15.00
//!   - Haiku 5.5 (<=100K base tier): 0.10 / 0.01 / 0.50; Haiku 4.5: 1.00 / 0.10 / 5.00
//!   - Any Claude version not listed above is treated as unknown (falls back to Opus 5.6 and appears in `unknownModels`).
//!
//! - OpenAI (`https://developers.openai.com/api/docs/pricing`):
//!   - Standard speed (<=272K short-context tier):
//!     - GPT-6.3 / 6.2 Astra: 8.00 / 0.40 / 40.00; GPT-6 Astra: 10.00 / 1.00 / 50.00
//!     - GPT-6.2 / 6.1 Sol (regular top fallback): 2.00 / 0.10 / 10.00; GPT-6 Sol: 2.00 / 0.20 / 10.00
//!     - GPT-6.1 Terra: 1.00 / 0.05 / 5.00
//!     - GPT-6 Luna: 0.10 / 0.01 / 0.50
//!   - Fast speed (`-fast` suffix): 2x standard across input, cached input and output.
//!   - OpenAI does not price cache writes separately; if reported, they are weighted at the input rate.
//!   - Models not on the price page (e.g. `gpt-6-terra`, `gpt-6.1-luna`, `gpt-6.1-sol-daybreak`) are unknown.
//!
//! - Gemini (`https://aistudio.google.com/docs/pricing`):
//!   - Gemini 4 Carbon (regular top fallback): 4.00 / 0.20 / 20.00
//!   - Gemini 4 Neon: 3.00 / 0.15 / 15.00
//!   - Gemini 4 Hydrogen: 1.50 / 0.075 / 7.50
//!   - Effort suffixes (`-low`, `-medium`, `-high`, `-xhigh`, `-max`) are stripped for lookup only; the model name is
//!     kept as written. Models not on the price page (e.g. `gemini-4-argon`, `gemini-pro-orchestrator-*`) are unknown.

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

const CLAUDE_FABLE_5_2: ModelRates = ModelRates::claude(8.0, 0.20, 40.0);
const CLAUDE_FABLE_5_1: ModelRates = ModelRates::claude(10.0, 0.25, 50.0);
const CLAUDE_FABLE_5: ModelRates = ModelRates::claude(10.0, 1.00, 50.0);
const CLAUDE_OPUS_5_6: ModelRates = ModelRates::claude(4.0, 0.20, 20.0);
const CLAUDE_OPUS_LEGACY: ModelRates = ModelRates::claude(5.0, 0.50, 25.0);
const CLAUDE_SONNET_5_6: ModelRates = ModelRates::claude(2.0, 0.10, 10.0);
const CLAUDE_SONNET_5: ModelRates = ModelRates::claude(2.0, 0.20, 10.0);
const CLAUDE_SONNET_4_6: ModelRates = ModelRates::claude(3.0, 0.30, 15.0);
const CLAUDE_HAIKU_5_5: ModelRates = ModelRates::claude(0.10, 0.01, 0.50);
const CLAUDE_HAIKU_4_5: ModelRates = ModelRates::claude(1.0, 0.10, 5.0);

const OPENAI_ASTRA_6_2: ModelRates = ModelRates::plain(8.0, 0.40, 40.0);
const OPENAI_ASTRA_6: ModelRates = ModelRates::plain(10.0, 1.00, 50.0);
const OPENAI_SOL_6_2: ModelRates = ModelRates::plain(2.0, 0.10, 10.0);
const OPENAI_SOL_6: ModelRates = ModelRates::plain(2.0, 0.20, 10.0);
const OPENAI_TERRA_6_1: ModelRates = ModelRates::plain(1.0, 0.05, 5.0);
const OPENAI_LUNA_6: ModelRates = ModelRates::plain(0.10, 0.01, 0.50);

const GEMINI_CARBON: ModelRates = ModelRates::plain(4.0, 0.20, 20.0);
const GEMINI_NEON: ModelRates = ModelRates::plain(3.0, 0.15, 15.0);
const GEMINI_HYDROGEN: ModelRates = ModelRates::plain(1.5, 0.075, 7.5);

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

/// Strips trailing effort suffixes on Gemini model ids for price lookup only.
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

/// Strips a trailing `-YYYYMMDD` date suffix (e.g. `claude-opus-5-6-20260901` -> `claude-opus-5-6`).
fn strip_date_suffix(name: &str) -> &str {
    if let Some((prefix, tail)) = name.rsplit_once('-') {
        if tail.len() == 8 && tail.bytes().all(|b| b.is_ascii_digit()) {
            return prefix;
        }
    }
    name
}

fn claude_rates(lower: &str) -> Option<ModelRates> {
    let canonical = strip_date_suffix(lower).replace('.', "-");
    match canonical.as_str() {
        "claude-fable-5-2" => Some(CLAUDE_FABLE_5_2),
        "claude-fable-5-1" => Some(CLAUDE_FABLE_5_1),
        "claude-fable-5" | "claude-fable-5-0" => Some(CLAUDE_FABLE_5),
        "claude-opus-5-6" | "claude-opus-5-5" => Some(CLAUDE_OPUS_5_6),
        "claude-opus-5" | "claude-opus-5-0" | "claude-opus-4-8" | "claude-opus-4-7" | "claude-opus-4-6"
        | "claude-opus-4-5" => Some(CLAUDE_OPUS_LEGACY),
        "claude-sonnet-5-6" | "claude-sonnet-5-5" => Some(CLAUDE_SONNET_5_6),
        "claude-sonnet-5" | "claude-sonnet-5-0" => Some(CLAUDE_SONNET_5),
        "claude-sonnet-4-6" => Some(CLAUDE_SONNET_4_6),
        "claude-haiku-5-5" => Some(CLAUDE_HAIKU_5_5),
        "claude-haiku-4-5" => Some(CLAUDE_HAIKU_4_5),
        _ => None,
    }
}

/// Looks up the price rates for `(provider, model)`.
/// Returns `(rates, true)` when listed in the price table, or `(regular_top_model_rates, false)` when unknown (U9).
pub fn rates_for(provider: &str, model: &str) -> (ModelRates, bool) {
    let lower = strip_context_tag(&model.to_ascii_lowercase()).to_owned();
    match provider {
        "claude" => match claude_rates(&lower) {
            Some(rates) => (rates, true),
            None => (CLAUDE_OPUS_5_6, false),
        },
        "openai" => {
            let (base, fast) = match lower.strip_suffix("-fast") {
                Some(b) => (b, true),
                None => (lower.as_str(), false),
            };
            let known = match base {
                "gpt-6.3-astra" | "gpt-6.2-astra" => Some(OPENAI_ASTRA_6_2),
                "gpt-6-astra" => Some(OPENAI_ASTRA_6),
                "gpt-6.2-sol" | "gpt-6.1-sol" => Some(OPENAI_SOL_6_2),
                "gpt-6-sol" => Some(OPENAI_SOL_6),
                "gpt-6.1-terra" => Some(OPENAI_TERRA_6_1),
                "gpt-6-luna" => Some(OPENAI_LUNA_6),
                _ => None,
            };
            match known {
                Some(rates) => (if fast { rates.doubled() } else { rates }, true),
                None => (OPENAI_SOL_6_2, false),
            }
        }
        "gemini" => {
            let base = strip_gemini_effort(&lower);
            match base {
                "gemini-4-carbon" => (GEMINI_CARBON, true),
                "gemini-4-neon" => (GEMINI_NEON, true),
                "gemini-4-hydrogen" => (GEMINI_HYDROGEN, true),
                _ => (GEMINI_CARBON, false),
            }
        }
        _ => (CLAUDE_OPUS_5_6, false),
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
