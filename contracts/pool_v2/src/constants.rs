pub const CONTRACT_NAME: &str = "democratized_prime_pool_v2";
pub const CONTRACT_VERSION: &str = env!("CONTRACT_BUILD_VERSION");

// Re-export common constants:
pub use democratized_prime_lib::common::constants::ATTRIBUTE_ACTION_NAME;

pub const MAX_LENDER_BORROWER_REQUIRED_ATTRS: usize = 10;

pub const EVENT_TAG_PREFIX: &str = "demo-prime";

/// `SubMsg` reply id for instantiating the repo token CW20 from pool `instantiate`.
pub const REPO_TOKEN_INSTANTIATE_REPLY_ID: u64 = 1;
pub const ATTRIBUTE_ADDRESS: &str = "address";
pub const ATTRIBUTE_AMOUNT: &str = "amount";
pub const ATTRIBUTE_BORROWER: &str = "borrower";
pub const ATTRIBUTE_BORROWER_REQUIRED_ATTRS_JSON: &str = "borrower_required_attrs_json";
/// Attribute key for collateral; value is JSON object (denom -> amount string). Uses `_json` suffix for JSON payloads.
pub const ATTRIBUTE_COLLATERAL_JSON: &str = "collateral_json";
/// Remainder swept to the liquidator on a bad-debt write-off (denom -> amount string).
/// Emitted only when that remainder is non-empty. `collateral_json` stays the requested seizure.
pub const ATTRIBUTE_SWEPT_COLLATERAL_JSON: &str = "swept_collateral_json";
pub const ATTRIBUTE_CONTRACT_STATE_JSON: &str = "contract_state_json";
/// Full `RateParamsV1` JSON on instantiate and `UpdateRateParams`. Uses `_json` suffix for JSON payloads.
pub const ATTRIBUTE_RATE_PARAMS_JSON: &str = "rate_params_json";
pub const ATTRIBUTE_CUSTODIAN: &str = "custodian";
pub const ATTRIBUTE_LENDER: &str = "lender";
pub const ATTRIBUTE_LENDER_REQUIRED_ATTRS_JSON: &str = "lender_required_attrs_json";
pub const ATTRIBUTE_LIQUIDATOR: &str = "liquidator";
/// Pool config `liquidation_access` on every Liquidate (auditability of who was allowed).
pub const ATTRIBUTE_LIQUIDATION_ACCESS: &str = "liquidation_access";
/// `"true"` when this Liquidate matched a live directed-sale offer; `"false"` on every classic Liquidate.
pub const ATTRIBUTE_DIRECTED_SALE: &str = "directed_sale";
/// Updated directed-sale offer map (denom -> amount string, or `"{}"` when cleared) emitted on
/// `Repay`, `Borrow`, and `Liquidate` only when sync changed the stored offer. Uses `_json` suffix
/// for JSON payloads.
pub const ATTRIBUTE_DIRECTED_SALE_OFFER_JSON: &str = "directed_sale_offer_json";
/// Seconds in one day, for expressing second-based lifetimes in whole days.
pub const SECONDS_PER_DAY: u64 = 24 * 60 * 60;
/// Longest `expires_at` after block time accepted when an adjustment increases an amount.
pub const DIRECTED_SALE_MAX_LIFETIME_SECONDS: u64 = 7 * SECONDS_PER_DAY;
/// Deadline of a directed-sale offer, as nanoseconds. `"0"` on cancel.
pub const ATTRIBUTE_EXPIRES_AT: &str = "expires_at";
/// Applied signed deltas after clamp (denom -> signed amount string).
pub const ATTRIBUTE_APPLIED_JSON: &str = "applied_json";
/// Directed-sale nonce after a successful borrower mutate.
pub const ATTRIBUTE_VERSION: &str = "version";
pub const ATTRIBUTE_BORROW_RATE: &str = "borrow_rate";
pub const ATTRIBUTE_BORROW_INDEX: &str = "borrow_index";
pub const ATTRIBUTE_LEND_RATE: &str = "lend_rate";
pub const ATTRIBUTE_LIQUIDITY_INDEX: &str = "liquidity_index";
pub const ATTRIBUTE_UTILIZATION: &str = "utilization";
pub const ATTRIBUTE_RECIPIENT: &str = "recipient";
pub const ATTRIBUTE_REQUIRE: &str = "require";
pub const ATTRIBUTE_SENDER: &str = "sender";
pub const ATTRIBUTE_SCALED_AMOUNT: &str = "scaled_amount";
/// Value is JSON array of asset ids. Uses `_json` suffix for JSON payloads.
pub const ATTRIBUTE_STATE: &str = "state";
pub const ATTRIBUTE_SUPPORTED_COLLATERAL_UPDATED_JSON: &str = "supported_collateral_updated_json";
/// Value is JSON array of asset ids. Uses `_json` suffix for JSON payloads.
pub const ATTRIBUTE_SUPPORTED_COLLATERAL_REMOVED_JSON: &str = "supported_collateral_removed_json";
pub const ATTRIBUTE_REPO_TOKEN_ADDRESS: &str = "repo_token_cw20_address";
/// Underlying amount of bad debt booked on liquidation (lending base units).
pub const ATTRIBUTE_BAD_DEBT_UNDERLYING: &str = "bad_debt_underlying";
/// Remaining reserve `deficit_underlying`.
pub const ATTRIBUTE_DEFICIT_UNDERLYING: &str = "deficit_underlying";
/// Unbacked `accrued_reserve` closed by WithdrawReserve (lending base units).
/// Always present on that response, including 0.
pub const ATTRIBUTE_UNBACKED_RESERVE_WRITEOFF: &str = "unbacked_reserve_writeoff";
/// Backed `accrued_reserve` left booked after WithdrawReserve (lending base units).
/// Always present on that response, including 0.
pub const ATTRIBUTE_ACCRUED_RESERVE_REMAINING: &str = "accrued_reserve_remaining";
/// Pool config `bad_debt_loss_allocation` when a liquidation hits the bad-debt path.
pub const ATTRIBUTE_BAD_DEBT_LOSS_ALLOCATION: &str = "bad_debt_loss_allocation";
