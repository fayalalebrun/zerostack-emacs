//! Cost accounting tests.
//!
//! The interesting case is the Anthropic-native route: its `input_tokens`
//! excludes the cache tiers it still bills, so `billable_input_tokens` folds
//! cache reads (0.10×) and cache writes (1.25×) back in at the base input rate.
//! Every other route reports `input_tokens` inclusive of the cached subset.

use crate::pricing::{billable_input_tokens, estimate_cost};

#[test]
fn non_anthropic_routes_price_raw_input_tokens() {
    // OpenAI/Gemini/OpenRouter fold the cached subset into `input_tokens`, so
    // adding the cache fields again would double-count.
    assert_eq!(billable_input_tokens(false, 1_000, 900_000, 0), 1_000);
    assert_eq!(billable_input_tokens(false, 0, 5, 7), 0);
}

#[test]
fn anthropic_routes_fold_cache_tiers_into_billable_input() {
    // 1_000 raw + 10_000 cached at 0.10× (=1_000) + 2_000 creation at 1.25×
    // (=2_500).
    assert_eq!(billable_input_tokens(true, 1_000, 10_000, 2_000), 4_500);
}

#[test]
fn anthropic_billable_input_rounds_to_nearest_token() {
    // 3 cached → 0.3 → 0.
    assert_eq!(billable_input_tokens(true, 0, 3, 0), 0);
    // 5 cached → 0.5 → 1 (round half away from zero).
    assert_eq!(billable_input_tokens(true, 0, 5, 0), 1);
    // 4 created → 5.0 exactly.
    assert_eq!(billable_input_tokens(true, 0, 0, 4), 5);
}

#[test]
fn anthropic_without_cache_usage_matches_raw_input() {
    assert_eq!(billable_input_tokens(true, 12_345, 0, 0), 12_345);
}

#[test]
fn anthropic_billable_input_is_what_makes_a_cached_turn_cost_real_money() {
    // The shape that motivated the fix: a long cached prefix re-sent every
    // turn. 5_000 uncached input, 200_000 cache reads, 5_000 cache writes.
    let billable = billable_input_tokens(true, 5_000, 200_000, 5_000);
    assert_eq!(billable, 5_000 + 20_000 + 6_250);

    // Priced at Claude Sonnet rates ($3 in / $15 out per million). The input
    // side alone is 6.25× the raw-input price: exactly the cache tiers that the
    // raw `input_tokens` count leaves out.
    let cached_aware_input = estimate_cost(billable, 0, 3.0, 15.0);
    let raw_input = estimate_cost(5_000, 0, 3.0, 15.0);
    assert!((cached_aware_input / raw_input - 6.25).abs() < 1e-9);
    assert!(
        estimate_cost(billable, 1_000, 3.0, 15.0) > estimate_cost(5_000, 1_000, 3.0, 15.0) * 3.0,
        "a long cached prefix must not price like a short uncached prompt"
    );
}

#[test]
fn estimate_cost_scales_per_million_tokens() {
    assert!((estimate_cost(1_000_000, 0, 3.0, 15.0) - 3.0).abs() < f64::EPSILON);
    assert!((estimate_cost(0, 1_000_000, 3.0, 15.0) - 15.0).abs() < f64::EPSILON);
    assert!((estimate_cost(500_000, 200_000, 3.0, 15.0) - (1.5 + 3.0)).abs() < f64::EPSILON);
}

#[test]
fn estimate_cost_is_zero_for_free_models() {
    assert_eq!(estimate_cost(1_000_000, 1_000_000, 0.0, 0.0), 0.0);
}
